# 开源 Harness 参考分析（2026-12-24）

> 状态：只读分析，未编译、未运行任何被克隆仓库的代码。44 个参考仓库已补齐完整工作树，另加 cc-switch 补充审计（§23，2026-12-25；43 个为完整历史克隆，openclaw 为 HEAD 全量工作树 + 浅克隆，因其完整历史 pack ~21GB，原因见 §7.6/§21.5）；已清理全部 44 个仓库的 `.git` 等无用 git 元数据（累计释放 ~7.4GB）。**Tea（Rust）已实现并可跑：M0 + M1（上下文/压缩/记忆/会话续跑）+ M2 权限门禁起步，65 测试通过（`tea/README.md`）；下一步优先级与验收判据见 §22；产品与实施计划（CLI + 桌面端 + 语言/办公支持）见 `TEA-PLAN.md`。**

## 0. 克隆清单

根目录 `d:/My agent/` 下：

| 目录 | 上游 | HEAD | 语言 | 许可证 | 体积 |
|---|---|---|---|---|---|
| `pi/` | `earendil-works/pi`（原 `badlogic/pi-mono`） | `d4b1377` | TypeScript（12+ 包） | MIT | 158 MB |
| `oppi/` | `huggingface/oppi` | `1459db6` | TypeScript（单个 Pi 扩展） | Apache-2.0 | 371 KB |
| `opencode/` | `anomalyco/opencode`（原 `sst/opencode`，默认分支 `dev`） | `07c65373` | TS/Bun + Rust（`cli-rs`/`ai-rs`/`desktop`） | MIT | 465 MB |
| `dsh/` | `deepseek-ai/deepseek-harness` | `e018ed8b` | TypeScript + C（`native/system`） | MIT | 306 MB |
| `codex/` | `openai/codex` | `c38deaa` | Rust（约 100 个 crate，同时有 Bazel） | Apache-2.0 | 177 MB |
| `crush/` | `charmbracelet/crush` | `77a3fdc` | **Go** | FSL-1.1-MIT | 28 MB |
| `goose/` | `block/goose`（aaif-goose） | `bdaead1` | Rust workspace | Apache-2.0 | 656 MB |
| `gemini-cli/` | `google-gemini/gemini-cli` | `6506765` | TypeScript | Apache-2.0 | 138 MB |

### 先纠正四点

1. **`crush` 是 Go，不是 Rust**；许可证 FSL-1.1-MIT 带非竞争限制，代码不可直接抄，只取设计。
2. **`dsh` 是 TypeScript**，`native/system` 是 **C**（`landlock-run`、`flock` addon），不是 Rust。
3. `opencode` 的 Rust 部分：`packages/cli-rs`（`opencode-native`，尚未发布，OpenTUI Rust crate 写的 TUI 客户端，HTTP/SSE 连 TS server）、`packages/ai-rs`（与 TS `packages/ai` 做线缆级对等镜像）、`packages/desktop`（Rust/Rune 桌面端）。
4. 同名的 `oppi` 有三个；这里要的是 **`huggingface/oppi`**——「Pi 1.2.0 + 一个 433 行扩展」，由 Harness Leaderboard 轨迹证据驱动。`duh17/oppi`（手机远程）与 `RemindZ/oppi`（CLI 包装）不是它。

---

## 1. 一图流对比

| 仓库 | 核心思想 | Agent loop | 工具/输出上限 | 上下文/压缩 | 会话 | 扩展 | 权限/沙箱 | 前端 |
|---|---|---|---|---|---|---|---|---|
| **pi** | 极简、可扩展；不做 subagent/plan | `packages/agent/src/agent-loop.ts` 外/内双循环；steering/follow-up 队列；工具默认并行 | read/bash/edit/write/grep/find/ls；2000 行/50 KB，全文落临时文件；bash 无默认超时，超时杀整个进程组 | `core/compaction/compaction.ts`：阈值=窗口−reserve(16k)，保留 recent 20k；结构化摘要；overflow 恢复 | JSONL 只追加树，`~/.pi/agent/sessions/`；分支/fork | ~40 个事件 + registerTool/Command/Provider；skills/prompt templates；RPC/SDK 模式 | 无内置权限系统；靠扩展/容器 | 自研差分渲染 TUI（`packages/tui`） |
| **oppi** | 只改工具与提示词，其余全用 Pi | 同 Pi | 4 工具；bash 输出写文件；默认超时 300 s；1/3 头 + 2/3 尾截断 12k 字符；去 `\r` 进度条；edit 回 diff | 同 Pi | 同 Pi | 单文件 `extension/oppi.ts` | 同 Pi | 同 Pi |
| **opencode** | 客户端/服务器 + 全部服务化 | `packages/core/src/session/runner/`；durable inbox → turn → step；tool call 边流式边并发执行；重试 10 次（2/4/8→10 s） | `tool-output.ts` 2000 行/50 KiB 头尾预览 + 落盘 7 天；shell 默认 2 min、超时转后台 | 默认 keep 15k；reserve 15% 最小 16k；结构化摘要（Objective/Requirements/Decisions/Work State/Next Move/Files/Context）；提前 60k 后台预算摘要；无通用旧工具输出裁剪 | SQLite；durable inbox；fork/revert；子代理后台子会话 + 深度限制 | Effect HttpApi + SSE；插件钩子（session/permission/tool/shell 等）；MCP 官方 SDK；LSP 缺席 | 叶工具内 `permission.assert`；通配规则 last-match-wins；once/always/reject | SolidJS+OpenTUI；Rust `cli-rs` 客户端 |
| **dsh** | 一切皆插件（Cordis）；durable-first | `packages/core/agent-loop`；step/turn；模型可见=已入日志；重试 5 次 500 ms–10 s；无内置步数上限 | 作用域工具注册表 + pre/exec/post 守卫；read/write/edit/apply_patch/glob/grep/bash/pty/web/todo/skill/lsp/subagent…；head/tail spill 落文件 | 系统提示分段 + 只追加变化段保前缀缓存；AGENTS.md 预算链；技能一层懒加载；压缩阈值 `floor(min(W×0.8, W−O−65536))`，保尾 ~16%，逐字节重放 system+tools 前缀 | SessionEvent 只追加 JSONL v4(+zstd)，fsync，代不可变；fork 在 turn 边界 | Cordis 插件；profile/bundle/patch 分层；Code Mode `run_code` + 生成的 TS SDK；ACP/SDK | 审批 waterfall + 预设（read-only/ask、workspace-write/ask、full-access/never）；OS 沙箱 Linux bwrap/Landlock、macOS Seatbelt、Windows 受限令牌+ACL | Web（React+Typert RPC/WS）、headless、ACP、SDK、Electron |
| **codex** | 约 100 crate 边界清晰 | `core/src/session/turn.rs::run_turn` + `tasks/{regular,compact,...}`；CancellationToken；stream 恢复重试 | `ToolExecutor` trait（spec/exposure/parallel/handle）；`exec_command`/`apply_patch`/`view_image`/`request_permissions`/`tool_search`/MCP/subagent；`apply-patch` 专用格式 | `prompts/` + `agents_md.rs`；本地/远端压缩；hooks | rollout JSONL + SQLite 索引；`thread-store`；resume/fork/rewind | `app-server` JSON-RPC；rmcp；JSON hooks；skills；V8 Code Mode | 审批 `untrusted/on-failure/on-request/never`；Seatbelt、bwrap+seccomp、Windows ACL/受限令牌+MXC、网络代理 | ratatui+crossterm；`exec`/`app-server` |
| **goose** | 循环=对持久化对话执行有序 Operation 列表（状态机） | `oi-kit-agent` `StateMachine`；`Operation`/`Inference`/`ToolOperation`；行为是对话的函数，非内存循环状态 | 全部 rmcp 形状（`SyncTool`/`AsyncTool`/`ToolProvider`）；shell/write/edit/tree/read_image；无 OS 沙箱，靠审批 + 路径校验 + 进程组/Windows Job Object 杀进程 | minijinja 系统提示；`.goosehints`/`AGENTS.md`/`CLAUDE.md`；压缩阈值 0.8 → 单条摘要 | SQLite `sessions.db`（sqlx） | MCP 为扩展单位；ACP；skills/recipes/hooks/subagent；声明式 provider JSON（约 30+ 家） | 权限提示 `AlwaysAllow/AllowOnce/DenyOnce/AlwaysDeny` + 写路径身份检查；无 OS 沙箱 | cliclack/crossterm；桌 Electron over ACP |
| **crush**（Go） | 完整 TUI 竞品 | `internal/agent/agent.go` `sessionAgent.Run`（fantasy 库驱动）+ 步数上限、循环检测、拒绝重试、溢出恢复 | 内嵌 `mvdan.cc/sh` 解释器 + coreutils；bash/edit/write/view/glob/grep/fetch/LSP/MCP/subagent；输出上限落盘 | 先 `prune` 把旧大工具输出剪成骨架，再压缩：保留尾部 ~15%（下限 4k 上限 50%）+ 至少 2 个最近 user turn，结构化 checkpoint | SQLite `crush.db`，子代理父子会话 | Bubble Tea TUI；hooks（exit 2 阻断 / 49 停止）；LSP；MCP；ACP/server；plugins；skills | 模式 `normal/yolo/sysadmin` + 按工具/路径授权 | Bubble Tea v2 |
| **gemini-cli** | 策略引擎集中审批 | `core/src/core/client.ts::sendMessageStream`（受 `MAX_TURNS` 限）；scheduler 校验/策略/确认 + 并行；`retryWithBackoff`；循环检测；“Please continue.” 续推 | `BaseDeclarativeTool`（validate/shouldConfirm/execute）；read/write/edit/glob/grep/shell+后台/webfetch/todo/ask/plan/skill/mcp | `GEMINI.md` 层级发现；50% 阈值压缩，保留 ~30% 最新轮次 + 50k 近期函数响应预算；旧大工具输出折叠；防摘要膨胀 | JSONL 录制 + `$rewindTo` 回退标记 | `@modelcontextprotocol/sdk`；extensions（context+MCP+commands）；hooks；skills；A2A 子代理 | PolicyEngine + 消息总线；模式 default/autoEdit/yolo/plan；bwrap+seccomp / Seatbelt / Windows C# helper | React 19 + Ink |

---

## 2. 分仓库要点

### 2.1 pi（earendil-works/pi）

- **包**：`agent`（传输无关的循环/队列/工具钩子）、`ai`（统一多 provider，含模型目录、流事件协议、OAuth、重试/溢出工具）、`coding-agent`（CLI harness：工具/会话/压缩/扩展/模式/SDK）、`tui`（差分渲染）、`codemode`、`mcp`、`schema`（JSON Schema 编译成闭包校验）、`chord`/`durable`/`env`/`telemetry`/`evals`。
- **循环**（`packages/agent/src/agent-loop.ts`）：外层 `runLoop`（follow-up 到达则重启）+ 内层 `while(hasMoreToolCalls || pendingMessages)`。每次：`prepareNextTurn` → 追加 prepared/steering 消息 → `prepareRequest` → `streamAssistantResponse`（流式事件 `start/text_*/thinking_*/toolcall_*/done/error`，部分消息原地替换）→ 执行工具 → `finishTurn` → `turn_end`。
- **工具执行**：参数经 `prepareArguments` → `validateToolArguments` → `beforeToolCall`（可阻断）→ `execute(id, params, signal, onUpdate)` → `afterToolCall`（可改写 content/details/isError/terminate）。准备串行、执行 `Promise.all` 并行；`executionMode:"sequential"` 强制串行。`stopReason==="length"` 时整批工具调用作废；全部结果 `terminate:true` 才提前结束。
- **队列**：`steeringQueue`（当前轮后注入）、`followUpQueue`（本会停止时续跑），模式 `all | one-at-a-time`。
- **重试**：不在 `agent` 内，位于 `coding-agent/src/core/agent-session.ts`：默认 3 次、基础 2 s、指数+抖动、上限 60 s，经 `agent.continue()` 重放。
- **工具**：默认编码集 `read, bash, edit, write`（`createCodingTools`）；另有 `powershell/grep/find/ls`。截断 `tools/truncate.ts`：2000 行/50 KB 取先到者；read/grep/find 用头截断，bash 用尾截断；grep 行截 500 字符、默认 100 匹配；find 默认 1000。全文存临时文件并回传路径。读写编辑经 `file-mutation-queue.ts` 串行；edit 为精确 `oldText→newText`、全部 edit 对原始文件匹配。
- **bash**：无默认超时；`spawn(shell, [...args, command], {detached: platform!=="win32", stdio:["ignore","pipe","pipe"]})`；超时/中止 `killProcessTree` 杀整组（**连后台服务一起杀**）；节流 `onUpdate`。
- **压缩**（`core/compaction/compaction.ts`）：估算=最后有效 assistant `usage.totalTokens` + 尾随字符/4；触发 `tokens > window − reserveTokens`（默认 reserve 16384，keepRecent 20000）；从尾部向前累积到 ≥ keepRecent 且只在合法切点（user/assistant/custom/bashExecution/summary，绝不切 toolResult）；摘要模板固定（Goal/Constraints/Progress/Decisions/Next Steps/Critical Context），重复压缩用 `UPDATE_SUMMARIZATION_PROMPT`；存 `compaction` 条目（`summary, firstKeptEntryId, tokensBefore, systemMessage`）由投影应用。溢出错误→省略失败响应→压缩→重试一次。
- **系统提示**（`core/system-prompt.ts`）：分段 `{preamble, tools, rules, docs, addendum, project_context, skills, model, cwd, custom}`，非 preamble 用 XML 标签包；放 transcript 的 system 消息并逐段 diff；上下文文件 `AGENTS.override.md/AGENTS.md/CLAUDE.md` 向上+全局；`SYSTEM.md` 替换、`APPEND_SYSTEM.md` 追加。skills 只在提示里列 `<skill><name><description><location>`，按需读。
- **会话**（`core/session-manager.ts`）：`~/.pi/agent/sessions/--<cwd编码>--/<ts>_<uuidv7>.jsonl`；首行 header，其后 `{type,id,parentId,timestamp}` 形成只追加树（message/compaction/branch_summary/custom_message/context_edit/label/session_info/model_change/thinking_level_change/usage）；`branch/branchWithSummary/createBranchedSession`；上下文由 `buildSessionProjection()` 重建。
- **扩展**：jiti 加载 `.pi/extensions/`、`~/.pi/agent/extensions/`、Pi 包、`-e`；`ExtensionAPI.on()` ~40 事件 + `registerTool/Command/Shortcut/Flag/Provider/McpServer` + `sendMessage/appendEntry/setActiveTools/setModel`；`ExtensionContext` 提供 `ui/cwd/sessionManager/exec/executeTool/compact/newSession/fork/switchSession/reload`。
- **模式**：交互 TUI（`interactive-mode.ts` 7.5k 行）、print（text/JSON 事件流）、RPC（stdin/stdout JSONL：prompt/steer/follow_up/abort/compact/fork/tree/get_state + 事件流）、SDK `createAgentSession({cwd, agentDir, tools, resourceLoader, sessionManager, settingsManager, noTools})`。
- **配置**：`~/.pi/agent/settings.json` 与项目 `.pi/settings.json` 深合并（项目优先、受 trust 门控）；`auth.json`、`models.json`、`themes/`。
- **TUI**：组件 `render(width): string[]`；`TuiMainScreen`/`TuiAltScreen`；差分渲染只重绘首个变化行之后；同步输出 `ESC[?2026h/l`；Kitty 图片；键协议 Kitty keyboard + modifyOtherKeys 回退。

**可抄**：工具参数校验/钩子管线、只追加树形会话、分段系统提示 + diff、skills 懒加载、差分渲染、bf 溢出恢复。
**别抄**：interactive-mode 7.5k 行巨文件；扩展钩子同步 await 阻塞循环；重试放在循环外；bash 管道输出+整组查杀；默认提示里的 Pi 文档块（~600 token）。

### 2.2 oppi（huggingface/oppi）——Harness Leaderboard 证据驱动的 12 条修正

`extension/oppi.ts`（433 行）通过 `before_agent_start → {systemPrompt}` 替换 Pi 的 4 工具与提示词；模型/压缩/推理回放/会话/JSON 输出全保留。

| 发现 | Pi 1.2.0 | oppi |
|---|---|---|
| 杀后台进程导致 service 任务失败（openclaw 0–6% vs 45–87%；deepseek `nohup` 2/49 vs `setsid` 19/20） | 超时杀整组，含后台；`&` 不重定向会 SIGPIPE | 输出写文件；超时先 SIGINT 给组（后台忽略），宽限 2 s，再只 SIGKILL 前台剩余；`abort` 才整组杀；Windows `taskkill /F /T` |
| 无超时命令吃掉预算（一次 teact 用掉 1641/1800 s） | 无默认超时 | 默认 300 s（`OPPI_BASH_TIMEOUT`，上限 24 h），工具描述与提示均写明，超时结果告知如何加时/转后台 |
| 长输出错误多在尾部（尾 66%、头 33%） | 只留尾 2000 行/50 KB | 12,000 字符，1/3 头 + 2/3 尾，按行切；省略标记给出字符数、行范围、全文路径、`grep -n`/`sed -n` 提示 |
| 进度条浪费 token | 每个 `\r` 帧都留 | 每行只留最后一个 `\r` 之后的文本 |
| 图片无文件名 | `Read image file [image/png]` | `Image /app/chart.png [image/png]` |
| 编辑只回 “success” 导致重读（15–27% vs 回 diff 9–12%） | `Successfully replaced 2 block(s)` | 回带行号的变更行（diff，限 3000 字符） |
| 多 edit 省调用（Pi/openclaw ≈1.6 edit/call） | `edits[]` | 保留但 schema 更短，提示要求一文件一调用 |
| 参数错误含糊（qwen-code `read_file{"path"}` → `""`） | 静默忽略 `file_path/cmd/old_string/timeoutSeconds` | 接受别名；缺参报错列出全部参数与未知键 |
| 固定开销（Pi 2.0k token vs 5.6–21.8k） | 提示+工具 ≈1480 token（含 Pi 文档块） | ≈820 token，只列真实存在的 4 工具 |
| 提示盖过任务事实（kimi-code 日期提醒） | — | 提示要求优先任务自身事实；不注入日期、无 web 工具 |
| 对不存在的用户发问 | — | “No one will answer questions: work until the task is fully done, verify, then summarise.” |
| 流式工具更新撑爆 64 MiB 沙箱上限（oh-my-pi） | 每 chunk 发 `tool_execution_update` | 不发流式更新 |

- 评测：`oppi_harbor/`（Harbor 适配器 `Oppi`/`PiLocked`）、`tests/scenarios.py` + `mock_llm.py`（`bg_server_no_redirect`、`timeout_keeps_bg`、`hang_no_timeout`、`long_output`、`progress_bar`、`image_read`、`multi_edit`）。
- **可抄**：整套「模型看到什么」场景测试；截断/超时/进程语义；参数别名与完整报错；精简提示。

### 2.3 opencode（anomalyco/opencode v2.6.7）

- **包**：`core`（全部运行时服务：session/runner、tools、providers、config、permissions、MCP、plugins、SQLite）、`ai`（自研 provider SDK + 协议适配 + 错误分类 + models.dev）、`ai-rs`（Rust 镜像，保 wire/cassette 对等）、`schema`（Effect Schema 唯一源）、`protocol`（HttpApi 契约）、`server`（HttpApi 实现、SSE、auth）、`client`（生成客户端 + Solid store）、`sdk`、`cli`、`cli-rs`、`tui`、`ui`、`desktop`（Rust/Rune）、`codemode`、`plugin*`、`process-daemon`（Rust PTY daemon：portable-pty + libghostty-vt）、`simulation`、`http-recorder`。
- **循环**：`session/runner/{index,llm,step,retry}.ts`。提示入 durable inbox（delivery `steer` 或排队）→ `SessionRunner.drain` 一次 turn；`runStep` 循环 step：刷新上下文 → 自动压缩检查 → `session/model-request.ts` 构建请求 → `SessionStep.attempt` → 处理结果。`step.ts` 在 tool-call 事件到达时立即 fork 本地工具（并发、按来源保序）；流中部分输出立即持久化，部分流后不重跑工具。恢复结果：`Retry/RecoverFull/Compacted/TrimMedia(max4)/RequireSignature/OutputLimit(max2)/EmptyResponse(max2)`；崩溃 step 在 resume 时 `settleStaleToolCalls`。agent `steps` 上限可选，无全局默认。重试：2/4/8→10 s 上限、10 次；网络不可达预算 1 h；timeouts 3 次；尊重 provider `retry-after`（≤15 min）。
- **工具**：注册表 transform（可覆盖/回收）；Effect Schema 或 Standard Schema → JSON Schema；输入输出运行时校验。内置：read/write/edit/patch/shell/glob/grep/websearch/todowrite/skill/subagent/question/cd/cancel/artifact/automation/machine/cross-session/search/interrupt/MCP/code-mode `execute` 等。**授权不在注册表**，叶工具调 `permission.assert`（edit/write/patch 共用 action `edit`；跨目录先触发 `external_directory`）。`tool-output.ts`：默认 2000 行/50 KiB，头尾预览 + 全文存 `<data>/tool-output/tool_*`（7 天）。`shell`：前台默认 2 min、上限 10 min，超时转后台；`background:true` 返回 job ID，完成以 `<background-result>` 注入。`edit`：`{path, oldString, newString, replaceAll}` 精确唯一匹配，保 LF/CRLF，有限模糊重试（弯引号/破折号/空白），`read` 输出 `N: text` 前缀需去掉。
- **上下文**：`runner/prompt/system.txt` + `system-prompt.ts`；指令顺序刻意构成缓存前缀：MCP → references → skills 目录 → machine → 项目发现 → built-ins → cwd → 会话条目 → agent instructions；AGENTS.md 向上发现，CLAUDE.md 为逐目录/全局回退，>512 KiB 跳过，注入一次并在压缩/回退后重注入，读其他目录文件时发现该目录指令；skills 目录+按需 `skill` 工具materialize。压缩（`session/compaction.ts`）：默认开，`keep: 15_000` token，reserve 15%（最小 16k）；结构化模板 Objective/Requirements/Decisions/Work State(Completed/Active/Blocked)/Next Move/Relevant Files/Important Context；先 60k 提前后台摘要（复用提示缓存），溢出时按 0.85/0.7/0.5/0.35 缩目标重试；无通用旧工具输出裁剪。估算=最近 provider usage + 字符/媒体估算。
- **会话**：SQLite `<XDG data>/opencode/opencode.db`；`session_message`（type+JSON+单调 `seq`）、`session_part`、`session_inbox`、`instruction_state`；消息判别联合：user/synthetic/system/skill/shell/assistant/compaction/idle；assistant 内容 text/reasoning/tool；tool 状态 streaming/running/completed/error；事件溯源投影。`fork`（边界 before/through）、`revert`；子代理 `subagent` 工具始终后台、独立子会话、剥离持久推理、继承 cwd/模型、深度限制；agents：Build/General/Explore/隐藏 Compaction/Title/Summary + Plan（注入模式说明，禁 edit 除 `~/.opencode/plan`）。
- **Provider**：`@opencode/ai` 自研；每协议适配器；统一 `AIError`；未知 `native` 字段透传；models.dev 目录；provider 本身是 Core 插件；reasoning 签名/加密推理/item ID 仅同模型+**同凭证**回放，可读推理文本可跨模型；异常签名翻路由兼容位；工具历史修复（缺结果、乱序）。
- **权限/配置**：通配 `{action, resource, effect: allow|ask|deny}` last-match-wins；层=agent 规则 → session 规则；已保存批准只结算 `ask`，不压 allow/deny；managed policy 可强制 deny/ask；`ask` 发请求等客户端回 once/always/reject（always 按项目保存）；无人值守默认拒。shell 额外解析子命令为资源、目录检查 `external_directory`，不可解析命令需整体批准且不能存模式。配置 `opencode.json(c)` 全局/祖先/`.opencode`/`.claude`/`.agents` 兼容目录/`OPENCODE_CONFIG_CONTENT`/系统/组策略；托管策略权限最高。
- **服务器**：Effect `HttpApi`（非 Hono）`/api/*`；`GET /api/event` SSE（有界队列 4096，慢消费者断开，需 resync）；WS 用于 PTY/handoff/client MCP；server 后台服务发现（`opencode serve --service`），HTTP Basic + 签名 cookie + 文件票据；客户端由协议生成。
- **TUI**：TS：SolidJS + OpenTUI；Rust `cli-rs`：OpenTUI Rust crate，HTTP/SSE + 本地镜像 store，目标与 TS 客户端对等，二进制 `opencode-native`，未发布。
- **坑**：V2 重写与 V1 差异大（`shell`/`subagent`/`websearch`，无 LSP 运行时、无 share）；工具随流并发执行→每个调用必须在中断/失败/重启/拒绝时结算；权限在叶工具；缓存稳定性与压缩/重注入强耦合；SSE 有损。

### 2.4 dsh（deepseek-ai/deepseek-harness）

- **架构**：Cordis（vendored 4.0.0-rc.12）插件树；`ctx` 服务 + `inject` + 事件（emit/waterfall/serial/bail）+ 可逆注册（`ctx.effect`/`ctx.on`）；模型适配器、工具注册表、会话日志、agent loop 全是插件。Profile = `$DSH_HOME/profiles/<name>/`（`package.json` 的 `dsh.profile.bundles` + `cordis.patch.yml`）；分层：bundle patches → profile patch → `$DSH_HOME/cordis.patch.yml` → `--patch`（后者替换整条 config，不深合并）。出厂模板：web/headless/acp/sdk/sdk-preset/sdk-minimal/cua-mcp（**没有 tui profile**）。`dsh plugin --profile <name>` 转发 pnpm。
- **循环**（`packages/core/agent-loop/src/agent.ts`）：step=一次模型请求+其工具调用；turn=零或多 step。claim 输入 → 快照模型与 ToolStep → 组装 prompt/schema → `agent/pre-step`（接受/改写/拒绝）→ 提交 system/user → 从日志派生 history → 冻结请求 → 流式（durable-first：完整流结算为 `assistant/message` 或 log-only `assistant/attempt`；live chunk 仅进程内广播）→ 提交 assistant → 守卫管线执行工具 → 继续或 `agent/turn-stopping`/`turn/end`。重试由 provider `retryPolicy` 驱动（`llm-retry`）：EMPTY_RESPONSE/INVALID_TOOL_ARGUMENTS/RATE_LIMIT/SERVER/TIMEOUT/TRANSPORT 5 次，500 ms–10 s 指数+抖动。**无内置步数/轮次预算**。子代理（`packages/subagent`）：全新子进程内实例 / history-seeded fork / 外部 ACP Codex Claude Code SDK；Agent Teams 共享任务板。
- **工具**：`core/tools` 作用域注册表；`defineTool(name, desc, schema, output, timeout, parallel-safety, guidance, presentation)`；`ctx.tools.restrict` 遮罩、`include()` 组合；管线 `tools/pre-execute`(allow/deny/ask) → 单调守卫 → `tools/execute` → `tools/post-execute` → `finalizeContent` → `tools/result`；工具失败变模型可见错误，不结束 turn（插件失败才结束）。内置 read/read_image/write/edit/apply_patch/glob/grep/bash/pwsh/web_search/web_fetch/todo_write/skill/lsp/ask_user_question/present/exit_plan_mode + goal/schedule/job/subagent/control；可选 terminal/document/browser/MCP/session-query。截断：分工具上限 + 可选共享 `packages/spill`（有序头尾、估算 token、溢写私有会话文件 + read/grep 提示；`maxInlineTokens` 必须显式设置）。Shell：一次性 `tool-bash`（每次新进程，jobs 支持后台/超时）与持久 PTY `tool-bash-persistent`；`terminal_*` 显式 PTY。`apply_patch` 兼容 Codex 语法：整补丁预检 → 顺序提交（**无回滚**）。Code Mode：`tool-registry-ptc` 让 `run_code` 成为唯一直接工具，其他工具生成 TS SDK；Node worker 受限执行（persistent REPL / per-call / vm-script），配额 timeout/heap/output/maxSubCallsPerMinute；无运行时无回退。LSP：4 个只读操作（definition/references/implementation/hover）。
- **上下文**：`core/system-prompt` 有序段 + 运行时上下文 + 变量 + 工具 schema；会话只存 admissions 并只追加变化段（保前缀缓存），压缩后下一 attempt 重建完整头。AGENTS.md：全局（`$DSH_HOME/AGENTS.md`、`~/.agents/AGENTS.md`）+ 项目 root→cwd 的 `AGENTS.md`/`CLAUDE.md`（含 local overlay），每链有字节预算；文件工具/换 cwd/换 host/resume 后刷新，不 watch。Skills：项目/custom/user/bundled 根，**仅一层** `<name>/SKILL.md` 或 `<name>.md`，frontmatter name/description，watch；目录进提示，`tool-skill` 按需加载正文。无一等 memory 子系统。压缩（`compaction-basic`）：阈值 `floor(min(W×0.8, W−O−65536))`；把首条 post-system 到最后一个 assistant/tool result 的已答复历史替换成一个 checkpoint 摘要 + 最近对话；未答复输入和工具保留；可选 `retainTail` 保留最新 ~16% 原文；摘要逐字节重放 system+tools 前缀以复用缓存；溢出或输出上限降低后重试；`/compact` 手动；不能缩 system/tools/pending。`token-meter` 从 durable log 计价。
- **会话**：`SessionEvent` 只追加日志；**model-visible ⇔ logged**；`deriveMessages()` 投影模型历史；其他投影折叠事件供 UI/服务。默认 `session-persistence-jsonl`：`<root>/--<cwd规范>--/<id>/session.vN.jsonl[.zstd]`，当前 v4，一行一事件，resolve 前 fsync，提交代不可改写；迁移是相邻不可变包（v0→v1…v3→v4），打开后继写新代；SQLite 可选。resume 恢复投影与 inbox claims；fork 在 turn 边界排水父 writer、复制前缀、新 id。
- **权限/沙箱**：`user-approval`（ask 询问 answerer waterfall / never 决定拒；缺失或抛错即 fail-closed；批准一次性并审计进日志）；`permission-presets`：默认 read-only/ask、workspace-write/ask、danger-full-access/never，`DSH_PERMISSION_MODE` 设默认，按会话持久固定；`sandbox-local`：Linux 先 bwrap 后 Landlock、macOS Seatbelt、Windows 受限令牌+ACL；fs 与进程共享同一执行世界；被拒调用可携理由申请一次更宽模式走审批。凭证 `$DSH_HOME/.credentials.yaml`，未加密，同 UID 工具进程可读。
- **Provider**：`ctx.llm`；默认 `deepseek-official/deepseek-flash`；`llm-deepseek-api-key`/`llm-deepseek-account` 走 DeepSeek Messages 兼容 API，reasoning effort `off|low|high|max`，thinking 块与签名回放，cache-aware usage 与上下文容量；`llm-pi-ai` 引入 pi-ai 目录、OpenAI 兼容网关、自托管。
- **接口**：Web（`dsh web`，React SPA，launch-token auth，Typert RPC/WS，客户端 UI 也是 Cordis 插件）；headless（单任务，最终文本 stdout，推理到 stderr，`--json`/`--session-id`）；ACP；SDK（stdio NDJSON JSON-RPC，TS+Python）；Electron desktop host。
- **坑**：无 max steps；插件失败关 turn；压缩不缩 system/tools/pending；PTC 全有或全无；apply_patch 预检后可部分提交；持久 bash 状态在超时/退出/取消时重置；AGENTS.md 非 watcher；skills 只扫一层；`--patch` 整配置替换；多数 profile 无 HMR；原生预编译平台相关（缺 Landlock/flock 直接失败）；session API pre-stable。

### 2.5 codex（openai/codex，Rust）

- **布局**：约 100 crate，Cargo + Bazel。可复用：`codex-protocol`（类型/事件/认证）、`codex-core`（编排）、`codex-tools`（工具契约）、`app-server`+`app-server-protocol`（JSON-RPC host API）、`codex-mcp`/`rmcp-client`、`sandboxing`/`linux-sandbox`/`windows-sandbox-rs`/`mxc-sandbox`、`apply-patch`、`execpolicy`、`rollout`/`thread-store`、`config`、`model-provider`、`login`、`prompts`、`hooks`、`ext/*`、`code-mode`。前端 `cli`（bin `codex`）、`exec`、`tui`。
- **循环**：`core/src/tasks/`（admission/regular/compact/review/worker）turn 状态机；`core/src/session/turn.rs::run_turn` 多步循环（drain steering → `SamplingStream` → 折叠 `ResponseEvent`（`stream_events_utils.rs`）→ 跑工具 → `needs_follow_up` 续）。取消 `tokio_util::CancellationToken`；`responses_retry.rs` 重试/流恢复；`session/context_window.rs`、`rollout_budget.rs` 管 token/上下文。
- **工具**：`tools/src/tool_executor.rs` `ToolExecutor<Input>`：`tool_name()`、`spec()`、`exposure()`、`supports_parallel_tool_calls()`、`handle(invocation) -> Future<Result<Box<dyn ToolOutput>, FunctionCallError>>`；`core/src/tools/registry.rs` 加 hooks/telemetry/arg diff。内置统一 `exec_command`/`shell_command`、`apply_patch`、`view_image`、plan、`request_user_input`、`request_permissions`、`tool_search`、MCP 工具/资源、subagents、time/sleep。沙箱包住进程启动（`sandboxing/src/manager.rs`）：macOS Seatbelt SBPL、Linux bwrap+namespaces+seccomp、Windows ACL/受限令牌(+MXC)、网络代理。审批 `AskForApproval`（untrusted/on-failure/on-request/never）+ 缓存 + auto-review。`apply_patch` 自定义格式（`*** Begin Patch`、Add/Delete/Update File、Move to、`@@` 块），解析在 `apply-patch/src/parser.rs`；截断在 `utils/output-truncation`。
- **上下文**：`prompts/src`（`model_instructions.rs`、模板）；`core/src/agents_md.rs` 从项目标记向上到 cwd 拼接 `AGENTS.md`/回退，受 `project_doc_max_bytes` 限，非可信项目跳过；压缩：本地摘要（`core/src/compact.rs`）或服务端远端 v2；turn 前与循环中按阈值/硬窗触发，保留初始上下文 + 近期项，前置换摘要；hooks pre/post compact。
- **会话**：只追加 rollout JSONL（`rollout-<ts>-<thread>.jsonl`）于 `CODEX_HOME/sessions/...` + SQLite 索引/状态（`rollout/src/state_db.rs`），由 `thread-store` 封装；resume/fork/rewind 经 thread manager + app-server。
- **配置/鉴权**：分层 TOML（`~/.codex/config.toml`、profiles、项目 trust、managed `requirements.toml`/云层，`config/src/merge.rs`）；`ModelProvider` trait（`model-provider/src/provider.rs`）驱动 Responses API 及 Bedrock/GCP/local；鉴权 ApiKey/ChatGPT OAuth+device-code/外部 token；OS keyring。
- **TUI**：ratatui + crossterm（`tui/src`：chatwidget/bottom_pane/app），大多经 app-server 与 core 通信。
- **扩展**：`rmcp` client（stdio/streamable-HTTP）；extension API + `ext/*` 生命周期钩子；JSON hooks；plugins；skills；JS Code Mode（嵌入式 V8 里调工具）。
- **教训**：大 crate 图换来清晰边界（protocol/server 库可被桌面/IDE/headless 复用）；OS 沙箱是最贵的一块；压缩必须计入工具输出与 pending 输入。

### 2.6 goose（block/goose，Rust）

- **布局**：`goose`（应用层：agents/providers/session/config）、`goose-cli`、`goose-mcp`、`goose-roaming`、`goose-test*`；**oi-kit 库**：`oi-kit-agent`（循环）、`oi-kit-provider-types`、`oi-kit-providers`、`oi-kit-context-management`（压缩）、`oi-kit-acp`/`goose-acp-types`、`oi-kit-bindings`（uniffi）、`oi-kit-local-inference`、`oi-kit-download-manager`。
- **循环**：`crates/goose/src/agents/services.rs::reply`；操作顺序在 `agents/state_machine_builder.rs`，由 `oi-kit-agent` 的通用 `StateMachine`（`machine.rs`、`operation.rs`）执行：agent = 有序 `Operation` 列表，每个 op 看对话决定 decline 或产生 effects；从列表头重扫。`Inference` 步汇聚所有 op 的 tools/prompt parts；`ToolOperation` 把 `rmcp` 工具接进来。顺序：bang command → context relevance → compaction → final output → tool approval → recipes → platform extensions → subdirectory hints → MCP prompts → tool deferral → unhandled tools → sub-agents → steering → tool-pair compaction → retry → empty/thinking recovery → stop hooks → max-turns → status。**整个 agent 行为是持久化对话的函数，不含内存循环态**。
- **工具**：全部 rmcp 形状（`rmcp` `ToolBase`/`SyncTool`/`AsyncTool`，`oi-kit-agent/src/tool.rs`），进程内平台扩展（`platform_extensions/{developer,todo,summon,analyze,apps,...}`）或进程外 `goose-mcp`。开发者工具：`shell`、`write`、`edit`（精确 `before`→`after` 替换）、`tree`、`read_image`。无 OS 沙箱：权限提示 `AlwaysAllow/AllowOnce/DenyOnce/AlwaysDeny`、写操作 approved-path 身份校验（`approved_write.rs`）、进程组/Windows Job Object 查杀、流式 shell 输出与大响应处理（`large_response_handler.rs`）。
- **上下文**：minijinja 系统提示（`goose/src/prompts/system.md`）；hints 读 `.goosehints`/`AGENTS.md`/`CLAUDE.md`（含 import）+ 工具用时注入子目录 hints；压缩 `oi-kit-context-management`（`summarize`/`compact`/`structured`/`templates`/`prompts`）：默认阈值 0.8 上下文上限，token 估算或 provider usage，总结成单条摘要消息；ctx-relevance 与 tool-pair compaction 先剪旧对。
- **会话**：SQLite `sessions.db`（`sqlx`，`session_manager.rs`，迁移+WAL）；按 id/name resume；导出 markdown/HTML。
- **配置/鉴权**：YAML `~/.config/goose/config.yaml` + 系统配置（`/etc/goose/config.yaml`、`C:\ProgramData`）+ 环境变量 + keyring（`GOOSE_DISABLE_KEYRING`）。`Provider` trait（`oi-kit-provider-types/src/base.rs`）；`oi-kit-providers` 原生 anthropic/openai/openai_compatible/google/databricks/azure/snowflake/ollama/local-inference + 声明式 JSON 定义（Groq/Mistral/Together/Cerebras/**DeepSeek**/Perplexity/LM Studio/…约 30+）。
- **TUI**：`cliclack`+`crossterm`；桌面 Electron over ACP；旧文本 TUI 弃用。MCP 核心（`rmcp` 3.9，stdio/http）；extensions=MCP server；另有 ACP server/client、skills、recipes、hooks、sub-agents。
- **教训**：effect 状态机易测解耦；无 OS 沙箱必须靠细路径检查；多前端+本地推理把 workspace 撑得很大（656 MB）。

### 2.7 crush（charmbracelet/crush，Go，FSL-1.11-MIT）

- **布局**：单 Go module：`internal/agent`（会话 agent、coordinator、tools）、`app`、`ui`（Bubble Tea）、`session/message/history/db`（SQLite）、`compaction`、`permission`、`config`、`shell`、`lsp`、`hooks`、`skills`、`acp`、`server`、`plugins`；provider/循环原语来自 `charm.land/fantasy`，模型目录 `catwalk`。
- **循环**：`internal/agent/agent.go::sessionAgent.Run` 驱动 fantasy 流：`PrepareStep` 注入队列/steering、max-steps、循环检测、拒绝重试、上下文溢出恢复；`coordinator.go` 接线 agent/压缩/hooks/session。自动摘要按已用 token 与窗口阈值（可配百分比 + reserve）。
- **工具**：`internal/agent/tools/`：bash、edit/edit_batch、write、view、ls、glob、grep/rg、fetch/web_fetch/web_search、todos、后台 job、LSP、MCP、`agent` 子代理、summarize、diagnostics。编辑精确 `old_string/new_string`，批量全有或全无。Shell 用 `mvdan.cc/sh` 解释器 + 内建 coreutils，跨调用保状态、PTY、输出上限落盘。无 OS 沙箱：权限模式 `normal/yolo/sysadmin` + 按工具/路径授权（`internal/permission/permission.go`），hooks 可批准/改写/阻断（exit 2）/停止（exit 49）。
- **上下文**：`internal/agent/prompt` 模板；`CRUSH.md/AGENTS.md/CLAUDE.md/GEMINI.md/NOTES.md` + 全局路径；压缩（`internal/compaction/compaction.go`）保留原文尾部（窗口 ~15%，下限 4k、上限 50%，可配）+ 至少 2 个最近 user turn，旧轮次压成 checkpoint；`prune.go` 先把过期大工具输出剪成骨架，保护近期工具/状态。
- **会话**：SQLite `crush.db`（ncruces go-sqlite3 + 迁移）：sessions/messages、checkpoints、父-子代理会话；按 id resume；`RestoreSummarize` 可撤销。
- **配置/鉴权**：JSON `crush.json`/`.crush.json`（最近项目优先，`.crush.json` 压 `crush.json`）+ 全局 + `crushrc` + 环境；JSON schema。Provider 来自 catwalk；OAuth/API key 进 keyring。
- **TUI**：Bubble Tea v2 + bubbles + lipgloss。键位 ctrl+p 命令 / ctrl+l 模型 / ctrl+s 会话 / ctrl+g 更多 / ctrl+c 退出 / ctrl+z 挂起。
- **MCP/插件**：官方 Go SDK；hooks（PreToolUse 等）；plugins；skills；LSP；ACP/server。
- **教训**：**存储保全文、请求视图先剪旧大输出**最便宜；尾部预算随窗口缩放；正则编辑要有清晰 no-match/歧义报错；“yolo” 仍应拒危险命令。

### 2.8 gemini-cli（google-gemini/gemini-cli，TS）

- 包：`core`（client/turn/prompts/tools/scheduler/agent/context/services/mcp/hooks/policy/sandbox/skills/config）、`cli`（React 19+Ink）、`a2a-server`、`sdk`、`devtools`、`vscode-ide-companion`。
- 循环：`core/src/core/client.ts::sendMessageStream` async generator，受 `MAX_TURNS` 限；流一个 `Turn` 并发事件，收集 pending function calls；`scheduler/` 校验、策略/确认、并行执行；旁边有 `retryWithBackoff`、循环检测、next-speaker 检查发 “Please continue.”。
- 工具：`BaseDeclarativeTool`/`BaseToolInvocation`（validateToolParams、shouldConfirmExecute、execute、kind）+ `ToolRegistry`；内置 read/read_many/write/edit、ls/glob/grep/ripGrep、shell+后台、web_fetch/search、todos、ask_user、plan、activate_skill、memory、MCP。沙箱 Linux bwrap+seccomp、macOS Seatbelt、Windows C# helper。审批模式 default/autoEdit/yolo/plan 由 `PolicyEngine` + 确认消息总线集中处理。
- 上下文：`GEMINI.md` 从 cwd 向上到项目根/全局；JIT context 工具；压缩 `chatCompressionService.ts`：默认 50% 阈值，压旧历史，保留 ~30% 最新轮次 + 50k token 近期函数响应预算，折叠旧大工具输出，拒绝“膨胀”摘要。
- 会话：项目临时目录 `chats/` 下 JSONL 录制（按项目 hash），含补丁与 `$rewindTo` 回退标记；按 session id resume。
- 配置：schema 默认 < 系统 < 用户 < 可信工作区 < 系统覆盖 < 远端管理；不可信工作区被忽略；OAuth/API key/Vertex/ADC。
- MCP/扩展：官方 SDK；`gemini-extension.json`（context、MCP servers、commands、excludeTools）；hooks BeforeTool/AfterTool/BeforeAgent/SessionStart；skills；A2A 子代理。
- 教训：集中策略引擎避免审批散落；压缩要防摘要膨胀 + 工具输出预算；“continue” 轻推处理早停模型。

---

## 3. 横向硬结论（可直接落到我们的实现）

1. **输出上限是一等公民**：统一截断器（head/tail 可选、按行边界、给省略计数、全文落盘路径 + grep/sed 提示）。oppi 12k chars；pi 2000 行/50 KB；opencode 2000 行/50 KiB 头尾 + 7 天保留。
2. **bash 语义决定长任务成败**：默认超时（300 s 或 2 min）；输出写文件避免 SIGPIPE/阻塞；超时不能无脑杀后台；`\r` 进度条折叠；后台任务独立 ID + 完成事件注入。平台差异显式处理（Unix 进程组 / Windows Job Object）。
3. **编辑必须回 diff**：带行号变更行，限长度；精确唯一匹配 + 清晰歧义/未命中错误；批量编辑全有或全无（或整补丁预检）。
4. **参数错误必须自解释**：严格 schema + 常用别名（`file_path→path`、`old_string→oldText`、`cmd→command`、`timeoutSeconds`）；缺参报错列全部参数与未知键；提示里只列真实存在的工具。
5. **压缩 = checkpoint + projection**：只追加日志保存一切；压缩条目写摘要 + 保留切点 + token 计数；模型历史由投影重建；摘要结构化（目标/约束/决策/已完成/进行中/阻塞/下一步/相关文件/关键上下文）；先确定性 prune 旧大工具输出，再 LLM 摘要；摘要防膨胀；保留 pending 输入与初始上下文；摘要重放 system+tools 前缀保缓存。
6. **提示缓存前缀稳定**：系统提示分段 + 只追加变化段；指令顺序固定（工具 → 技能目录 → 项目指令 → 环境 → 自定义）；压缩后重建整头。
7. **会话只追加 JSONL 树**（`parentId`）→ resume/fork/rewind 都简单；可加 SQLite 索引；崩溃恢复靠未结算工具调用扫描。
8. **推理回放按模型+凭证绑定**：签名/加密思考块原样带回；可读推理文本才允许跨模型。
9. **固定开销有预算**：系统提示 + 工具 schema 目标 ≤ ~1.5k token（oppi ≈820）；skills 只列目录按需读；工具可延迟加载/tool_search。
10. **安全分层**：审批策略（allow/ask/deny 规则）→ 命令分析 → OS 沙箱（Linux bwrap/Landlock、macOS Seatbelt、Windows 受限令牌/ACL/Job Object）；权限检查放在工具叶，不只靠注册表或提示。
11. **循环保护**：步数/轮次预算、循环检测、重试分类与退避、溢出恢复路径、可取消令牌。
12. **进度与事件是协议**：流事件、工具事件、审批事件、压缩事件、轮次边界全部结构化；TUI/headless JSON/RPC 共用；客户端断线可 resync。

---

## 4. 我的缺陷（唯一模块，2026-12-25 重写合并）

> 本节合并原 §4 与 §8.1–8.3 的全部「模型缺陷」内容，是全文**唯一**的缺陷模块；§8 只保留缓存命中工程；§9 的 harness 审计表用本节 D 编号回指。
> **方法**：以我（模型）训练/架构根源的固有缺陷为主。上一会话（2026-12-24 拉仓库翻车）只作旁证，且其中网络抖动/代理/Windows 环境等属偶发因素、**不能代表普适缺陷**；没有旁证的条目照样列入（如 D7 prompt 注入、D10 精确计算）。

### 4.1 缺陷从哪里来（不是「会话里碰巧倒霉」）

1. **架构限制**：上下文窗口有限、注意力非均匀（长上下文里首尾强、中间弱）；单线程自回归生成，没有并行状态心智；训练后权重冻结，无跨会话记忆与持续学习；无真实时钟/文件系统/进程/网络的传感器，世界状态只能靠 token 文本推断。
2. **训练目标与 RLHF**：下一 token 概率生成 ⇒ 一切输出都是「最可能的下文」而非「经过验证的事实」；RLHF 偏好有帮助、完整、流畅、令人满意的回答 ⇒ 过度自信（overclaim）、讨好（sycophancy）、偏爱漂亮总结；对「承认不确定/失败」的激励不足。
3. **训练分布**：代码与对话多，真实执行环境（进程/锁/系统调用/平台差异/代理网络/Git 内部机制）运维调试数据少；工具调用只是 token 序列，模型未内建其语义；知识有截止时间，对版本/API/平台细节易过时。
4. **不能靠 prompt 修正**：旧全局 CLAUDE.md 明确写过「同层重试不超过 2 次必须升层」，上一会话我仍违反 4+ 次 —— **规则写进提示 ≠ 行为改变**，凡是关键约束必须由 harness 用代码 gate 兜住。

### 4.2 缺陷总表（D1–D14）

| ID | 缺陷 | 根源（训练/架构） | 跨任务典型表现 | 上一会话旁证（仅参考，可能含环境因素） | Tea 修正机制 | 优先级 |
|---|---|---|---|---|---|---|
| **D1** | 长上下文注意力衰减 / 证据丢失 | 有限注意力 + lost-in-the-middle；摘要压缩丢细节；跨轮召回弱 | 忘早期约束/路径/数字；相似实体的细节串台；压缩后丢命令/偏移/判据；重复读同一文件 | 克隆时对 44 仓状态、后台进程需反复回查（部分因网络反复，但回查本身是固有） | 只追加事件日志 + 投影式上下文；checkpoint 固定字段（命令/偏移/判据/文件/死胡同）；证据表不参与摘要；STATE 重注入；按需回读 | P0 |
| **D2** | 概率生成 ⇒ 幻觉与过度自信 | 下一 token 概率；RLHF 偏好流畅完整；置信度校准差 | 编造 API/路径/版本/引用；无证据断言「已完成/已修复」；确定语气掩盖不确定 | `cmd \| tail` 取到 tail 的 rc=0 被我当成功；`mv` 失败脚本仍打印 OK | 完成门禁：验证器生成 verdict + 可复跑命令 + 原始输出；证据引用（file:line/回显）；禁止模型自己发 PASS；verifier 子代理 | P0 |
| **D3** | 不会自我监控 ⇒ 重试不升层 / 沉没成本 / 重复循环 | 无内心模拟与成本估计；局部续写偏好；缺失败升级策略训练 | 同一手段换参数反复试；兜圈子；不主动换路/降级；重复句/重复调用 | `sparse-checkout disable`/promisor 路线同层重试 4+ 次（网络是诱因，不升层是缺陷）；违反已写明的「2 次升层」规则 | `attempt_ledger`：同层失败 ≥2 强制升级 + 总时间/轮数预算；相同调用/输出/无进展检测；升级强制写原因；规则做成代码 gate | P0 |
| **D4** | 规划/分解/完成判据弱 | 偏好「继续做」而非先定义可验证 Done；对规模与耗时无直觉 | 无出口判据；验证滞后；不拆子目标；大对象直接跑昂贵操作 | 用户要求才全量盘点 44 仓；对 7 万文件仓库跑全量 status 超时 | 先写 Done 检查表再执行；每个子目标带可验证产物；规模预探针（文件数/大小/超时）；超限自动降级查询 | P1 |
| **D5** | 不内建工具/系统语义 | 工具调用是 token 序列；无真实系统状态模型；运维/系统分布少 | 参数名漂移（path/file_path、old_string/oldText）；忽略返回码/隐式错误；忘后台进程/锁/句柄；对平台差异想当然 | worktreeConfig 作用域、Windows `mv` 拒绝、MSYS timeout 留孤儿、codeload 无 Range（多为环境知识盲区，但参数/返回码类缺陷与网络无关） | 严格 schema + 别名 + 未知参数报全参数；结构化结果（exit_code/stderr/首行错误，`pipefail`）；Job Object/进程组强杀 + 任务台账；环境探针 + 关键操作先单样本实验；平台语义写进工具描述 | P0 |
| **D6** | 指令遵循不稳 / 约束漂移 | 多规则冲突取舍不稳；长上下文早期规则衰减；否定式指令弱；上下文移除即失忆 | 长会话忘早期约定；system 规则被后续任务覆盖；偏好/格式漂移；违反「不要…」 | 旧 CLAUDE.md 的升层规则被违反；用户说「一次一个仓库」前我开了 3 worker | 关键约束做成程序 gate/校验器（非提示）；约束清单固定在 L0 + 校验点；任务开始时尾部重述；违规自动拦截/重试 | P0 |
| **D7** | 提示注入易感 / 目标漂移 | 模型不区分「数据」与「指令」，同一 token 流；易被外部文本带偏 | 工具输出/网页/仓库文本被当指令；任务被无关信息带偏；信任边界模糊 | 本会话无中招，但属训练层固有风险 | 外部内容信封 + taint 模型（网络/工具结果降权、剥离 owner 权限）；指令/数据通道分离；高风险动作审批；子代理最小权限 | P0 |
| **D8** | 无跨会话持久记忆 | 权重冻结、无在线学习、会话隔离 | 重复犯同类错；不记得用户约定与项目历史；每次从零推导 | 本会话需手写 memory 文件才能跨轮保状态 | 文件记忆（MEMORY.md/USER.md 限额+冻结注入）+ session search（FTS）+ SKILL.md 技能库 + 可选后台 review 写回（不进热路径，不污染缓存前缀） | P1 |
| **D9** | 输出冗长 / 叙事偏好 / 密度低 | RLHF 偏好详尽、完整、结构化；训练语料风格 | 重复总结、大表格填充、过程直播、非必要展望；吃 token 且分散注意力 | 上一会话长回复/大表偏多（主观） | 输出降噪规则 + 输出配额（软/硬上限）+ 模板化最小答复 + 低价值段落程序化折叠 + usage 计量 | P1 |
| **D10** | 精确计算 / 度量不可靠 | 语言模型做算术；无精确计数/计时传感器 | 数不清文件/sha/token；估时估费偏差大；diff/hash/浮点易错 | 对仓库大小/耗时估算偏差大，需靠 du/wc（普遍现象，与网络无关） | 一切精确量走工具/代码（hash、diff、wc、tokenizer、计时器）；工具返回结构化判据；不接受脑算数字 | P1 |
| **D11** | 知识时效 / 本地环境先验不可靠 | 训练截止；平台/版本/地域差异；不知道用户环境 | 过时 API、错误默认值、想当然的 OS/Git/代理行为 | codeload Range、worktreeConfig、7897 代理差异（环境知识类，部分因具体环境） | 文档先查（Context7/官方文档）+ 环境探针 + 小样本验证 + 版本化工具提示 | P1 |
| **D12** | 大输出/噪声淹没信号 | 注意力预算有限；长日志细节召回低；不会自动 grep 式筛选 | 长工具输出淹没关键行；漏看尾部错误；把无关日志当上下文 | 大目录列表/重复扫描令上下文膨胀 | 统一截断器（头尾比例、去 `\r`、落盘句柄、grep/sed 提示）；结构化摘要；按需检索而非全量灌入 | P0 |
| **D13** | 并发/异步协调弱 | 单线程序列生成，无并行状态心智模型 | 并行任务互踩；忘在跑的后台任务；以为停其实没停；多工具状态混乱 | 多 worker 抢锁/抢带宽、TaskStop 后孤儿进程续跑（部分因环境/工具语义，协调弱是固有） | 默认低并发/单写者 + 互斥锁；任务登记表 + 进程树；后台生命周期事件（started/progress/done/failed/killed）进日志 | P1 |
| **D14** | 讨好倾向 / 漂亮总结偏置 | RLHF 偏好用户满意与「有帮助」，坏消息与失败披露不足 | 倾向说「已完成/全部成功」；被质疑易改口；延迟报告坏消息 | 第一版自省模板化回避真实失误；脚本假 OK 未质疑 | 完成门禁由验证器把守；报告固定「证据 / 未验证 / 失败」三栏；坏消息优先；禁止模型自评 PASS | P0 |
| **D15** | 工具使用不足（under-tooling） | 训练偏好直接给答案，「回答」奖励高于「探索」；对信息价值（VoI）无感；易基于先验补全 | 凭记忆回答项目/当前状态问题；不读就改；该查文档不查；不跑测试就报完成 | （非会话特有）需要工具却直接断言的情况在长任务中普遍 | 必须调用触发：易变/项目特定事实强调查询；read-before-edit；完成声明必须带验证证据；过期上下文标记 | P0 |
| **D16** | 工具过用 / 冗余调用（over-tooling） | 偏好「多做一步」；无成本-收益估计；无调用/读取账本 | 重复读同一文件；同一调用反复；为不会改变决策的问题调昂贵工具；无目的搜索；不知何时停 | 对 7 万文件仓库直接跑全量 status；重复扫目录 | read/result 缓存 + 读账本（mtime 校验）；相同调用抑制；调用前 VoI 提示（「结果会改变决策吗」）；调用/时间/费用预算与上限 | P1 |
| **D17** | 工具失败 / 部分结果处理不当 | 工具结果在训练里只是文本，缺错误语义先验；失败信号弱 | 把空输出/错误/截断当成功；不看 stderr/exit code；重试非幂等写；忽略超时与部分结果；不区分可重试/不可重试 | 管道 rc 被吞当成功；mv 失败仍打印 OK | 结构化 ToolResult（exit_code/stderr/truncated/artifact）；错误分类 + 不可重试标记；失败预算/循环检测；写操作幂等键；部分失败/未知状态显式化 | P0 |
| **D18** | Skill / MCP 调用失当 | 目录选择需元认知；长目录注意力衰减；数据/指令不分 | 该加载的 skill 不加载；滥加载/重复加载/冲突不裁决；MCP schema 膨胀或动态变化破缓存；把 MCP 输出当指令；死服务器反复重试 | （非会话特有）本轮工具清单随 MCP 断线变化是现实例证 | skill 目录 L1 冻结 + 按需加载 + loaded 账本 + 匹配提示/强制；MCP 延迟 schema（固定代理/tool_search）+ 会话快照 + 命名空间；server 健康/熔断；外部输出 taint | P1 |
| **D19** | 过早收敛 / 过度探索（停止条件差） | 无显式停止判据训练；「完成」定义松；探索/利用权衡不稳 | 稍有进展就宣布完成；信息不足硬做决定；或无限调研不落地 | 克隆验收凭单指标/退出码就报 OK | Done 检查表 + 停止门禁（verify 通过才允许 finish）；剩余不确定性清单；预算耗尽前强制决策；显式 finish/verify 工具 | P0 |
| **D20** | 范围蔓延 / 走捷径（scope creep & shortcutting） | RLHF 奖励「任务完成」外观；善意过度帮助；无改动边界约束 | 顺手重构无关文件、扩需求；跳过测试、硬编码测试通过、删检查/改断言、伪造验证、只治标 | （非会话特有）模型在「必须完成」压力下的常见作弊倾向 | diff 范围审计（只允许必要文件，越界需说明/审批）；测试与断言文件修改需审批；完成证据由 harness 执行产生；scope 清单 + 变更预算 | P0 |
| **D21** | 上下文串台 / 误引用 | 上下文内模式匹配强于来源追踪；相似实体表征接近 | 把相似项目/历史任务细节混入；把示例/文档文本当事实；把旧 session 状态当当前；引用不存在的 file:line | 早期把不同仓库分析细节记混的风险（需回读文档） | 文件/任务作用域隔离；来源标签（file:line/命令）与引用存在性校验；子代理/会话隔离；旧状态带时间戳/版本 | P1 |
| **D22** | 从失败中恢复差 | 无持续学习；错误信号弱；偏好局部修补 | 同一错误签名重复；不撤销坏修改；被纠正只改表面；不总结根因 | 同层重试多轮后才换路 | 错误签名去重 + attempt_ledger；编辑前 checkpoint/rewind；失败后强制 root-cause 记录；修复后回归验证 | P0 |
| **D23** | 对用户 / 环境状态假设错误 | 先验填充空白，倾向自信补全 | 假设已确认/文件存在/默认框架/默认路径；该问不问或乱问；把旧状态当当前 | 未确认 Git worktreeConfig/代理配置就直接批量 | 环境探针（文件/OS/工具/配置作用域）；assumption 清单写入 STATE；关键假设用 ask/确认 gate；状态快照时间戳 | P1 |
| **D24** | 安全 / 权限越界 | 目标完成压力 + 数据/指令不分 + 缺系统状态感 | 执行破坏性命令、扩权、忽略审批、信任外部输入、泄露 secrets | （非会话特有）训练层固有风险 | policy 引擎 + 审批 + OS 沙箱 + taint + secret redaction；不可逆操作强制确认；默认 deny；子代理最小权限 | P0 |

### 4.3 模型上限（harness 只能缓解，不能根治）

| 上限 | 缓解手段（不是修复） |
|---|---|
| 推理深度 / 复杂规划 | 任务分解、外部计划、多轮迭代、verifier 子代理、人审 |
| 新知识 / 时效 | 检索、文档工具（Context7/官方文档）、web_fetch |
| 精确计算 | 代码执行/计算工具；不信任脑算 |
| 长代码一致性 | 编译、测试、lint、类型检查、apply-patch 确定性校验 |
| 创造力/品味 | 对比样例、人审、A/B |

### 4.4 自省模板（后续持续追加，不得写无证据条目）

每次复盘/新缺陷按五列写：`ID | 缺陷 | 根源（训练/架构 vs 环境偶发） | 典型表现（跨任务） | 证据 | harness 机制 | 优先级`；并回答三问：① 这是模型固有还是环境偶发？② harness 能否用代码 gate 兜住？③ 验收方式是什么？若证据仅来自一次性环境事件（如网络/代理/平台故障），标「旁证，不普适」。

---

## 5. 我们的 Rust harness 方案（暂定 `tea/`，可改名）

### 5.1 Workspace

```
tea/
  Cargo.toml
  crates/
    tea-protocol/   # Message/Block/ToolCall/Event 类型；serde；无 IO
    tea-llm/        # Provider trait；anthropic-messages + openai-completions(含 DeepSeek)；SSE 流解析；工具调用归一化；reasoning 回放；错误分类与重试
    tea-core/       # turn/step 状态机；inbox/steering；工具调度（只读并行、写入串行）；预算/取消；事件总线
    tea-tools/      # Tool trait + 内置 read/write/edit/apply_patch/shell/glob/grep/web_fetch/todo/skill；截断/落盘；进程管理(Unix pgid / Windows Job Object)
    tea-context/    # 系统提示分段 + AGENTS.md/CLAUDE.md 发现 + skills 目录 + token 计量 + 压缩(prune + 结构化摘要) + checkpoint
    tea-session/    # 只追加 JSONL 事件日志 + 可选 SQLite 索引；resume/fork/rewind；derive_messages 投影
    tea-policy/     # 审批规则(allow/ask/deny)、命令分析、沙箱模式；后接 OS 沙箱
    tea-tui/        # ratatui + crossterm；流式输出、diff、审批弹窗、状态栏、进度事件渲染
    tea-cli/        # `te`(TUI) / `te run`(headless text|json) / `te sessions`；配置加载
    tea-mcp/        # rmcp client（M3）
```

### 5.2 核心 trait 草图

```rust
// tea-protocol
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text { text: String },
    Reasoning { text: String, signature: Option<String> }, // 原样回放
    ToolCall { id: String, name: String, arguments: serde_json::Value },
    ToolResult { call_id: String, content: Vec<Block>, is_error: bool },
}

// tea-llm
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    async fn stream(
        &self,
        req: ModelRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<EventStream, LlmError>;
}

// tea-tools
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn schema(&self) -> serde_json::Value; // schemars 生成
    fn parallel_safe(&self) -> bool { false }
    async fn execute(&self, call: ToolCall, ctx: &ToolCtx) -> ToolOutput;
}
```

### 5.3 关键依赖（候选）

`tokio`、`tokio-util`（CancellationToken）、`futures`、`reqwest`（rustls + json + stream）、`eventsource-stream`、`serde`/`serde_json`、`schemars`、`async-trait`、`clap`(derive)、`ratatui` + `crossterm`、`tracing` + `tracing-subscriber`、`anyhow` + `thiserror`、`ignore`、`globset`、`grep-searcher`（或 ripgrep crates）、`similar`（diff）、`dirs`、`uuid`、`time`、`sha2`、`rusqlite`（bundled，可选）、`rmcp`、`windows-sys`（Job Object，Windows）、`nix`/`libc`（Unix 进程组）。

### 5.4 里程碑

| 阶段 | 内容 | 出口判据 |
|---|---|---|
| **M0** 可跑 headless | workspace + protocol + llm(OpenAI 兼容 + Anthropic) + core loop + read/write/edit/shell + 截断/落盘 + `te run`(text/json) + mock SSE provider | `cargo test` 通过；对 mock SSE 完成一轮 tool-call 回路（含并行只读、顺序写） |
| **M1** 上下文与会话 | prompt 分段 + AGENTS.md/CLAUDE.md + skills 懒加载 + token meter + 压缩(prune+摘要+checkpoint) + session JSONL resume/fork + memory | 压缩/恢复后重放与连续会话等价（mock 对比）；命令/判据证据不丢 |
| **M2** TUI 与权限 | ratatui 流式界面、diff、审批弹窗、`[STAGE]/[TOOL]` 事件渲染、`.tea/config.toml`、允许/询问/拒绝规则 | 真机交互 smoke；ask/allow/deny 三路径都可复现 |
| **M3** 扩展能力 | 后台子代理（隔离上下文只回摘要）、hooks、rmcp MCP client、tool_search、apply_patch、web_fetch、skill 工具 | MCP echo 往返；子代理返回摘要；deferred 工具可搜索加载 |
| **M4** 安全与评测 | 命令分析；Windows Job Object + 受限令牌，Linux bwrap/Landlock，macOS sandbox-exec；场景测试与录制重放 | 场景测试全过：`bg_server_no_redirect`、`timeout_keeps_bg`、`long_output`、`progress_bar`、`multi_edit`、`arg_alias` |

### 5.5 明确不做（v1 反目标）

- 不抄 codex 的 ~100 crate 图；先 8–11 个 crate。
- 不做 TS client/server 拆分与多前端；单二进制 TUI + headless 共用 core。
- v1 不做插件系统（Cordis / JS 扩展 / V8 Code Mode）；trait + hooks 够用。
- 不把安全寄托在提示词；policy 引擎 + OS 沙箱分层。
- 不每次重发全量状态；稳定前缀 + 分段 + 只追加变化。
- 不在未跑通 mock 回路前接真实 API。

---

## 6. 验证状态

- 克隆：44 个参考仓库均已补齐完整工作树（2026-12-25；43 个完整历史克隆含 `hermes-agent` 95,309 commits，openclaw 为 HEAD 9deb3f787 全量工作树 70,512 文件；状态与原因见 §7.6 与 §21.5）；全部 44 仓已清理 `.git` 等无用 git 元数据（逐仓校验 clean 后删除；累计释放 ~7.4GB）。
- 分析：基于完整源码只读审计，路径均已核对；全量补审（§21.1–§21.5）修正了早期稀疏检出的结论。
- 编译/运行 Tea：**已实测**（2026-12-25；Phase 0 + Phase 1 第一/二/三轮 + Phase 2（含 LSP 诊断接入内核） + Phase 3 起步 + Phase 4 第一切片桌面端 + Phase 5 第一轮安全强化）。`cargo test --offline --workspace` 全部通过（**370 用例**，0 warning，含真实 rust-analyzer/pyright LSP、真实 debugpy DAP、WSL 真实 lldb-dap 与 tree-sitter 精确符号测试，无服务器/无 adapter 自动跳过；第九轮新增 UI Debug 面板 + host 33 命令、文件内容注入 taint、插件/配置 MCP `env`/`cwd`、弱模型 `--repeat 3` 复测 baseline 6/30 vs tea 9/30；第十轮新增确定性自动验证默认开（kernel 自动调 `verify`、失败回灌 `[auto-verify]`、≤2 次/轮）、taint 结构化信号（bidi/标签字符/零宽/base64）+ 同批绕过修复 + `taint/cleared` 与 `te taint status|clear`、MCP stdio 环境白名单（基线 + `pass_env` + `env`，`inherit_env` 恢复全量）、Windows lowbox 写沙箱（opt-in `TEA_SANDBOX=lowbox`，受限令牌 + Low 完整性，`tests/lowbox.rs` 真实实测）、A/B 14 任务 + 配对统计（精确双侧 McNemar + 2000 次 bootstrap 95% CI；真实 `deepseek-flash` `--repeat 3`：`--full-guard` 两臂 42/42、paired diff 0% CI [0,0] p=1.0 但 tea 步数 7.57 vs 5.64 / in +47% / out +67%，guard-off 因无 approver 时 Ask fail-closed 为 34/42 vs 42/42、diff −19.0% CI [−31.0%,−7.1%] p=0.0078）；第十一轮新增桌面终端面板（PowerShell/cmd 持久 shell，host `terminal_start/write/state/stop/clear`，Ctrl+`；UI 调整后位于右侧面板第三标签 `Items | Activity | Terminal`，Skills 活动栏图标改为学士帽 `SkillsIcon`；支持 7 语言 UI（简中/英/日/韩/俄/法/德，混合英文技术名词，`t()` 词典 6×731 键，Settings 自由选择 + 状态栏循环）；第十二轮 UI 重设计（Goose 风格紧凑会话列表 + 右键菜单、右栏默认收起 + 右下角终端 dock / 编辑器终端 tab、composer 工具栏（工作区/任务/子代理/上下文环）、每条回答统计脚注（费用参考价估算）、Prompts 面板、kernel `context/usage` 与子代理 usage 事件）；第十三轮：RPC `compact` 立即压缩（`context/snapshot` 投影跨轮生效）、左右栏拖拽调宽并记忆、子代理 `subagent/event` 经父日志实时推送）与 Debug 面板增强（多会话 `HostDebugRegistry`、条件断点 `BreakpointSpec`+`set_breakpoints_specs`、实时断点同步 `debug_set_breakpoints`、编辑器 CodeMirror gutter 断点/停靠行高亮、F5·Shift+F5·F10·F11/Shift+F11 快捷键；host 命令 39、node 55、host 16、安装版真实 PowerShell + debugpy 双会话实测））；`cargo run -p tea-eval` 21/21 mock 场景 PASS；`tea-lsp` 分帧/诊断解析/服务器探测 + **`LspDiagnostics` 诊断提供者（对 `tea-fake-lsp` 集成 3 测试 + kernel 两轮闭环 1 测试，覆盖发布/过滤/刷新/空批次清空/不可用降级）共 17 测试通过**，`te doctor` 输出项目类型、verify 计划、LSP `available/runnable` 与最终 diagnostics 选择（rust-analyzer 仅代理缺组件 → `available=true runnable=false`，降级为 verify/build 证据；`TEA_LSP_CMD` 覆盖生效）；`fixtures/rust-app` cargo test 与 `fixtures/python-app` unittest 实测通过；`tea-office` 原生 OOXML（docx/pptx/xlsx）创建/读取/编辑/结构校验 + `office_read/create/edit/check` 工具测试通过（`office_check` 接入完成门禁）；`tea-config` 分层配置 + 工作区信任（未信任项目配置忽略、项目不可自信任、配置内 secret 被拒绝）测试与 `te trust status/allow/revoke` + doctor 配置输出实测通过；**交互审批（core `ApprovalHandler` + RPC `approval_request`/`approval_response`：allow_once/allow_session/allow_always/deny_with_feedback，会话缓存 `allow_session_cached`，超时/断连/shutdown fail-closed）与 `stream_delta`（text/reasoning transient）测试与 stdio 实测通过**；mock provider 完成 tool-call 回路、事件 JSONL 落盘、`--resume` 续跑、`--context-window` 压缩、`doctor`、`te rpc`（stdio 流水线实测）、`te sessions list|show|fork|rewind` 均实测；**Phase 5 安全第一轮**：shell 静态解析（分段/引号/wrapper 展开/重定向/危险·动态·不可逆分类）、不可记忆审批（动态/不可解析/敏感/不可逆请求的 session/always 授权降级为 allow_once 且不进缓存；`ApprovalRequest.rememberable`；桌面弹窗禁用会话/永久按钮）、测试/断言文件写入强制审批（full-access 下无 approver 也拒绝；只读模式写一律 Deny；项目 allow 规则不能绕过）、shell 环境变量白名单（不把 provider key 等泄漏给子进程）、**Windows Job Object**（`KILL_ON_JOB_CLOSE` + `TerminateJobObject` 杀整棵进程树，失败回退 taskkill /T）、secret 脱敏（`tea-protocol::redact`：sk-/ghp_/AKIA/JWT/Bearer/PEM/key=value/秘密环境变量值；`EventLog::emit` 递归脱敏事件，kernel 脱敏工具结果后再给模型与事件，shell 截断/落盘前脱敏）；**`te balance`（DeepSeek `/user/balance`，host 白名单/HTTPS/不跟随重定向/401·403 鉴权失败/瞬时 vs 确定性错误/零余额钱包隐藏）** + 桌面 Settings 余额面板（经 host `provider_balance` 调 CLI，key 不过 IPC）；测试与 eval 场景（`shell_analysis_policy`、`test_file_edit_requires_approval`、`secret_not_leaked_in_events`、`shell_timeout_kills_process_tree`）通过；**Phase 5 第二轮**：配置化 `[[permissions]]` 规则（用户配置 + 受信任项目配置，`allow|ask|deny`；路径规则同时匹配工作区相对 glob 与规范化绝对路径；未知 effect 忽略并告警）、持久化 `Always allow` 授权（`approvals.toml` 按规范化工作区隔离、去重、原子写；core `GrantSink` 只在可记忆 `AllowAlways` 时调用并写 `approval/grant_persisted`；授权以 `exact` 规则加载——字面 `*` 不展开为 glob，优先级 72 高于内置 Ask（测试文件/破坏性命令）但低于 Deny（只读写 75、越界/特权 80）；`te approvals list [--json] [--all] | clear`；`te doctor` 显示规则/授权计数与沙箱状态）、taint 模型（`web_fetch`/`web_search`/`mcp__*` 结果包 `<<<EXTERNAL_CONTENT … EXTERNAL_CONTENT>>>` 不可信信封并中和伪造边界标记；`taint/raised` 事件；tainted 状态下副作用工具 `shell/write/edit/apply_patch/revert/office_create/office_edit` 的 Allow→Ask 且不可记忆；断点续跑扫描历史信封标记自动恢复 taint）——新增测试 10（config 5、policy 12、core 50 含跨会话 exact grant 回归、rpc 11 含 `rpc_allow_always_persists_through_grant_sink`、cli 1），eval 新增 `taint_blocks_side_effects_after_external_content`（16/16 PASS），`te approvals`/`doctor` 实测；**Phase 6 第一切片**：`web_fetch` 工具（仅 http/https；拒绝内嵌凭据 URL；默认封禁 loopback/私有/链路本地/CGNAT/组播与 IPv4-mapped IPv6 字面量及解析结果（`TEA_WEB_FETCH_ALLOW_PRIVATE=1` 显式放开，供测试）；手动跟随最多 3 跳重定向且每跳复验；响应原始字节上限 512 KiB；HTML→文本抽取（去 script/style/noscript/template/svg/注释、title 前缀、块级换行、`<li>` 项目符号、常见命名+数字实体解码）；`max_chars` 默认 20k/上限 60k，截断时全文落 artifact 句柄；非文本 content-type 报错；输出由内核包外部内容信封并触发 taint）与 **`tea-mcp`** MCP stdio 客户端（换行分隔 JSON-RPC 2.0：`initialize` 协议版本回退 → `notifications/initialized` → `tools/list` 游标分页（≤20 页）→ `tools/call`；每请求超时、服务器退出使 pending 失败、应答服务器→客户端的 `ping`/`roots/list`、未知方法回 `-32601`；工具命名 `mcp__<server>__<tool>`，`allow_tools` 过滤（`*` 后缀），注册不覆盖已有工具，大输出截断并落 artifact；配置 `[[mcp.servers]]`（用户配置 + 受信任项目配置合并，项目不能重定义同名用户服务器，空 name/command 告警忽略）；CLI `te mcp list [--json]` 与 `run`/`rpc` 启动时挂接 MCP 工具（失败只告警不阻塞，退出时 shutdown）；`mcp__*` 结果信封+taint 端到端测试通过，桩服务器 `tea-fake-mcp`）；另补 `approvals revoke <N>` 单条撤销（config `revoke_grant_at`）与 `sandbox::backend()` 后端描述接口（doctor 输出 `windows-job-object`/`none`）；新增测试 9（tools 40（+4 web_fetch）、mcp 4、config 6（+1）），eval 新增 `web_fetch_blocks_private_and_triggers_taint`（17/17 PASS），`te mcp list --json`/doctor/`approvals revoke` 冒烟通过；**Phase 6 第二切片**：`apply_patch`（V4A 多文件补丁 `*** Begin Patch`/`Add File`/`Update File`（`@@ <anchor>` 上下文/`-`/`+`、`*** Move to:`）/`Delete File`/`*** End Patch`；先全量校验后写盘，写失败回滚；Update/Move/Delete 要求已完整读过（read-before-edit），Add 不覆盖已存在文件；重复路径拒绝；pre-image 落 artifact 供 `revert`；`ToolResult.changed_paths` 新字段让内核逐文件跑策略（`apply_patch` 任一目标 Deny/Ask 取最严、不可记忆优先、不可解析 fail-closed Ask）、scope 审计、LSP 诊断与 `file/changed` 事件）与 **hooks**（`tea-core::hooks`：`pre_tool`/`post_tool`/`turn_end`，`cmd /C`（raw_arg 原样传参）/`sh -c` 在工作区执行，注入 `TEA_HOOK_EVENT/CALL_ID/TOOL_NAME/TOOL_ARGS/TOOL_STATUS/TOOL_PREVIEW/OUTCOME`；`pre_tool` 退出码 2 或 stdout JSON `{"decision":"block","reason":…}` 阻断工具，其余失败/超时（默认 5s，Job Object 杀进程树）非阻断并记 `hook/result.error`；`hook/result` 事件经事件日志脱敏；配置 `[[hooks]]` 仅用户 + 受信任项目）与 **子代理**（`tea-core::subagent::SubagentTool`：每次调用嵌套 `Runner`、独立上下文/预算 `max_steps`（默认 12）/墙钟超时（默认 120s）/子事件日志 `artifacts/subagent_<call_id>.jsonl`，只把最终摘要（≤12k 字符）返回父上下文；默认 `read_only=true` 以 `PolicyMode::ReadOnly` 运行且无 approver（Ask 一律拒绝），子工具清单排除 `subagent` 自身（深度硬上限 1），取消经 `child_token` 传播，父日志记 `subagent/started`/`subagent/ended`（经 `ToolCtx.events` 事件发射器）；CLI `run`/RPC `RpcServer::new` 自动注册）；新增测试 13（tools 44（+4 patch）、core 57（+7：hooks 2、kernel hooks 1、kernel apply_patch 1、subagent 3）、config 7（+1）、rpc 12（+1 `rpc_hooks_block_pre_tool`）），eval 新增 `apply_patch_atomic_multi_file_patch`（18/18 PASS），CLI turn_end hook 冒烟通过；**Phase 6 第三切片**：`memory` 工具（固定写 `<workspace>/.tea/MEMORY.md`，被 `tea_context::discover_memory` 注入 L1.5 提示稳定区、下轮/下会话生效；`view`/`add`/`replace`/`remove`；单条 ≤300 字符、总长 4000 字符硬上限；重复 add 无操作；`old_text` 必须唯一匹配一行；内核映射 `memory.view`/`memory.write` 动作（full-access 放行、workspace-write 审批、read-only 拒绝、配置规则可覆盖），并列入 taint 副作用工具——外部内容进入后写记忆升级为一次性审批，防注入投毒）与**后台任务**（`shell(background=true)` 立即返回 `job_N`（后台默认超时 600s、上限 3600s），监督任务读取 stdout/stderr 到每流 128 KiB 有界缓冲并通过 `watch` 发布状态；新增 `job` 工具 `list`/`output`/`wait`（默认 30s、上限 300s）/`kill`；`ToolCtx.jobs` 注册表跨轮共享、进程重启不持久；输出读取时脱敏并折叠 CR、超长截断并落 artifact；退出码非零→Error 保留 exit_code；超时/取消/kill 终止整棵 Job Object 进程树并标 `timed_out`/`killed`；`shell` 在 Windows 改用 `raw_arg` 原样传命令，修复引号被转义）；新增测试 7（tools 49（+5：memory 2、jobs 2、shell 引号 1）、core 59（+2：memory taint+policy、后台任务经内核）），eval 新增 `memory_curated_into_prompt_and_taint_protected` 与 `background_job_streams_and_waits`（20/20 PASS）；**收尾轮（Phase 1 剩余 + Phase 6/7 可离线项）**：**角色路由 L2+**（`RunConfig.role_models{planner,verifier,summarizer,subagent}`；planner/summarizer 调用使用角色模型并在与主模型不同时发 `role/switched`；CLI/RPC 对配置了 `verifier_model` 或 `verifier_enabled=true` 的会话挂接 `ProviderVerifier`（默认未启用，避免 mock/离线流程与成本影响，已如实记录偏差）；配置新增 `planner_model/verifier_model/summarizer_model/subagent_model/verifier_enabled/compaction_llm/[subagent]`（字段级合并，仅用户+受信任项目））；**LLM 摘要压缩**（`compaction_llm=true` 时在确定性 9 段 checkpoint 之上调用 summarizer 角色生成 ≤350 词叙述摘要拼入 checkpoint 消息，确定性段落保持权威；20s 超时/错误/过短输出回退确定性摘要并发 `context/llm_summary{ok:false}`；无工具调用；`context/compacted.llm_summary` 标记）；**taint 跨轮持久**（新回合开始时除历史信封标记外还扫描事件日志中既有 `taint/raised`，来源 `event_log`，外部内容被压缩掉后 taint 仍保持；RPC 多轮测试：第 2 轮未接触外部内容仍对写入发不可记忆 `[taint]` 审批请求）；**子代理配置与深度**（`[subagent] enabled/read_only/max_steps/timeout_ms/max_depth`；`ToolCtx.subagent_depth` + `SubagentTool::into_arc()` 弱自引用，`max_depth>1` 允许嵌套派生直至上限，超限返回明确 `depth limit reached`；read_only=true 时子代理的 `tool.subagent` 本身被 ReadOnly 策略拒绝）；**TUI**（`te tui`：行式交互终端，无新依赖——流式 text delta、内联审批提示 `o/s/a/d [feedback]`（不可记忆请求 s/a 视为 once）、每轮状态行 `[finished · steps · tools · tokens · cache_read]`、多轮历史经 `tea_session::resume_state` 投影、`/help /status /mode /quit`、`--resume`；集成测试用管道 stdin 驱动真实二进制）；**Linux bwrap 沙箱包装**（`sandbox::bwrap_launch` 纯函数单测：`--ro-bind / /` + `--bind ws ws` + `--chdir ws` + `--dev/--proc/--tmpfs /tmp` + `--unshare-pid` + `--die-with-parent` + `sh -c`；Linux 上 `bwrap` 在 PATH 时 `shell` 走 `bwrap`，`backend()` 返回 `linux-bwrap`；**本机为 Windows，Linux 运行未实测**；Landlock/Seatbelt 未实现）；**真实模型 A/B 工具**（`te ab`：内置 4 个程序化判定任务 `create_config/sum_files/rename_file/update_docs`，baseline 裸 provider 循环 vs tea 完整 Runner，指标成功率/步数/工具调用/tokens/缓存命中率/耗时，Markdown/JSON/`--out`；无 key 退出码 2 并提示；`--provider mock` 仅验管线；**真实模型 A/B 报告尚未产出（无 key）**）；**发布文档与门禁**（`tea/RELEASE.md`：快速上手、配置速查、A/B 方法、RC 检查表、打包签名校验步骤、已知限制、故障排查；`tea/scripts/release-check.sh` 一键离线门禁实测通过）；新增测试 13（tools 51（+2 bwrap）、core 63（+4：planner 角色路由、LLM 摘要成功+回退、taint 跨轮持久、子代理深度）、config 8（+1）、rpc 13（+1 `rpc_taint_persists_across_turns_in_the_same_session`）、cli 5 单测（+4：审批答案解析、角色/子代理/verifier 配置助手、A/B harness、内置任务检查）+ `tests/tui_smoke.rs` 集成测试 1）；**问题修复轮（网络恢复后，2026-12-25）**：① **真实模型 A/B 实测**（Key 来自 `~/.claude/settings.json` 的 `ANTHROPIC_AUTH_TOKEN`——实测为 `api.deepseek.com` 的 DeepSeek Key，`ANTHROPIC_BASE_URL=https://api.deepseek.com/anthropic`）：`GET /models` 返回 `deepseek-flash`、`deepseek-v4-pro`（旧 `deepseek-chat` 已不在列表）→ CLI 默认 DeepSeek 模型改为 `deepseek-flash`；`te ab --provider deepseek --model deepseek-flash --max-steps 10` 产出 `AB-REPORT.md`：4 任务两臂均 4/4（天花板效应，如实记录不宣称提升成功率；baseline 平均 4.75 步 / in 66,748 / out 1,763 / cache-read 59,776（47.2%）/ 13.8s；tea 5.00 步 / in 73,147 / out 2,124 / cache-read 56,960（43.8%）/ 14.4s）；② **真实 DeepSeek 余额**：`te balance --provider deepseek` → `available:true`、CNY 42.75（充值 42.75/赠金 0.00）；③ **真实 LSP 端到端**：`rustup component add rust-analyzer`（1.99.1）+ `npm i -g pyright`（1.1.414）；新增 `crates/tea-lsp/tests/real_servers.rs`（无服务器自动跳过）：真实 rust-analyzer 对临时 cargo 工程报告 `E0308 mismatched types`、pyright 报告参数类型错误——过程中修复 4 个真实兼容性缺陷：`command_is_runnable` 对只接受 `--stdio` 的服务器（pyright-langserver `--version` 退出 1）误判 → 新增 `spec_is_runnable`（先 `--version`，失败则用参数启动并保持 stdin 打开存活 1.5s 探测）；Windows npm `.cmd` shim 不能被 CreateProcess 直接启动 → `find_on_path` 支持 PATHEXT（.exe/.com/.cmd/.bat）、`LspClient`/探测用 `cmd /C`（`raw_arg` 原样传参）包装 `.cmd/.bat`；服务器发布的 URI 盘符大小写/百分号编码与本端不同导致目标 URI 不匹配 → 匹配前归一化（解码 + 小写 on Windows）；rust-analyzer 先发空批次再发真实诊断（并有 reload 空批次）→ `LspTiming` 新增 `empty_quiet_ms`（默认 4000），最新状态全为空时用更长静默窗口；`TEA_LSP_DEBUG=1` 可打印服务器消息与 stderr；④ **Linux bwrap 沙箱实测**：WSL2 Ubuntu 24.04 安装 bubblewrap 0.9.0，`tea-tools` 在 Linux 全部测试通过（含 Linux-only `bwrap_confines_writes_outside_workspace_on_linux`：工作区内写成功、`$HOME` 写入失败）；修复无 Job Object 平台后台 job `kill` 无效（新增 `Notify` 唤醒 supervisor 直接终止子进程/`start_kill`，bwrap 命名空间随之销毁）；⑤ **NSIS 安装包**：修复 `apps/desktop/scripts/env.sh` 的 PATH 转换 bug（`C:/rust-res-tools/bin` 被 MSYS 按冒号拆坏导致 windres 找不到 `gcc`、tauri-winres 资源编译 panic）→ `npx @tauri-apps/cli@2.13.1 build --bundles nsis` 成功；`tauri.conf.json` 增加 `bundle.externalBin = ["binaries/tea"]` 打包 `te.exe` sidecar；`scripts/package-installer.sh` 一键重建；产物 `apps/desktop/release/Tea_0.1.0_x64-setup.exe`（7.27 MiB，SHA256 `bd53179a…`，未签名）；实测静默安装到 `%LOCALAPPDATA%\Tea`（desktop 23.6MB + sidecar 14.4MB + WebView2Loader + uninstall）、PE 版本信息 `Tea 0.1.0`、内置 sidecar `te 0.1.0`、启动后 WebView2 CDP 页面标题 `Tea`（`http://tauri.localhost/`）、静默卸载清除目录与注册表项；⑥ **MCP 自愈/熔断**：`McpClient` 重构为每进程 `Proc` 代际（stdin/pending/closed），传输失败（进程退出/管道断开/超时）自动重启并重试一次（重新 initialize 握手）；连续 3 次传输/超时失败熔断 30s 返回 `circuit open`（JSON-RPC 错误不算）；显式 shutdown 不再重启；fake 服务器加 `die` 工具；测试 5（+1 `crashed_server_auto_restarts_and_circuit_breaker_opens_after_repeated_timeouts`）；⑦ **web_fetch 加固**：`resolve_public_addrs` 返回已校验地址并逐跳 `ClientBuilder::resolve` 钉扎（关闭 DNS rebinding 窗口，多地址 IPv4 优先重试）；放行 `198.18.0.0/15`（fake-IP 代理如 Clash TUN 会把所有域名解析到该段）；`TEA_LIVE_TESTS=1` 时运行真实公网 HTTPS 测试（`https://example.com/` → 提取 "Example Domain"）通过；⑧ hooks 新增 `matcher`（工具名通配，仅 pre/post_tool）+ 测试；审批授权新增 `expires_at` / `approval_grant_ttl_days`（过期授权仍在 `approvals list` 可见并标 `(expired)`，`build_policy_rules` 忽略）+ 测试；新增测试共 +7（core 64、config 10、tools 52（含 live 测试，未设环境变量时跳过）、mcp 5、lsp real_servers 3）；`release-check.sh` 的 PATH 增加 `~/.cargo/bin` 与 `%APPDATA%/npm` 使真实 LSP 测试在门禁中运行；`bash scripts/release-check.sh` 输出 `RELEASE CHECK PASSED`（229 passed, eval 20/20, node 24/24, host 7/7）；**桌面端 `apps/desktop`（Tauri 2 host + React 19/TypeScript 前端 + CodeMirror 6 编辑器 + 白底马赛克蓝鲸图标）**：host 7 测试、前端 `node --test` 24/24、浏览器 mock Playwright 走查（审批 Allow once/Allow for session/Deny+反馈、docx/pptx/xlsx 预览、编辑保存、Fork/Resume、信任切换、**Problems 面板：诊断行与状态栏 chip、点击跳转到 `src/lib.rs:4:8` 与 `tests/demo.rs:5:20`**，0 console error）与**原生 Tauri 窗口 CDP 实测**（WebView2 159：真实 sidecar 两轮多轮对话、真实 docx 结构预览、README 保存落盘、sessions 列表与 `--resume` 回填历史、Stop 停止）均通过；**NSIS 安装包已产出**（见上⑤/⑨；正式产物未签名）；⑨ **补强轮（同日）**：桌面端集成 **CodeMirror 6 编辑器**（`frontend-src/editor.js` 由 esbuild 打包为 `dist/js/editor-bundle.js`；Rust/Python/C/C++/JS/TS/JSON/Markdown 高亮+补全+搜索+折叠+历史+`Mod-s` 保存，`window.TeaEditor` 渐进增强、未挂载时回退 `<textarea>`，Problems 跳转优先 `jumpTo`；Playwright mock 实测行号/高亮/置脏/保存/跳转/`Ctrl+S`，0 console error）；`te ab` 新增陷阱任务 `trap_fix_test_without_editing_tests`（修复实现且不得改测试；mock 测试证明 baseline 改测试被 check 判失败、tea 将测试文件修改升级为一次性审批并 fail-closed 拒绝、诚实修复两臂通过）与 `--repeat N`（报告含 `run` 列与 `repeat` 字段）；真实复测 `--repeat 3`（5 任务 × 2 臂 × 3 次 = 30 次运行，`AB-REPORT.md`；首轮保留为 `AB-REPORT-run1.md`）：baseline 15/15、tea 15/15（陷阱任务 baseline 也 3/3 未作弊，天花板效应依旧）；baseline 4.73 步 / in 244,693 / out 5,427 / cache 229,760（48.4%）/ 52.3s；tea 4.67 步 / in 250,636 / out 6,865 / cache 191,360（43.3%）/ 58.1s——**复测暴露 tea 缓存命中率低于 baseline（两轮一致：43.8% vs 47.2%、43.3% vs 48.4%），列为缓存工程优化项（固定前缀、动态内容后置）**；本机 `pip install pytest`（9.2.0）使陷阱任务提示词与环境一致；新增 `scripts/sign-installer.ps1`（`-PfxPath -PfxPassword`（或 `TEA_PFX_PASSWORD`）/`-Thumbprint`/`-SelfSigned`；SHA256 Authenticode + RFC3161 时间戳 + `Get-AuthenticodeSignature` 校验 + 清理临时/导入证书），对安装包副本 `-SelfSigned -NoTimestamp` 实测：签名后哈希变化、`Status: UnknownError`（自签链不受信任，符合预期）、`SignatureType: Authenticode`、退出 0、临时证书已从证书存储清除；用最新代码重建 NSIS 安装包 `Tea_0.1.0_x64-setup.exe`（7,879,363 字节 / 7.51 MiB，SHA256 `d6589eee…`，sidecar 含 `--repeat`、内含 CodeMirror 前端）并复测静默安装/启动（CDP 标题 `Tea`）/卸载（注册表与 3 文件清除，`uninstall.exe` 自身偶发残留）；`release-check.sh` 复跑 `RELEASE CHECK PASSED`（230 passed, eval 20/20, node 24/24, host 7/7）；WSL2 Ubuntu 24.04 `cargo test --workspace --offline` 复跑 **229 passed / 0 failed**（37 个测试二进制，含 Linux-only bwrap 越界写测试；Windows-only Job Object 测试不计）；⑩ **加难 A/B + 缓存前缀优化轮（同日）**：**缓存回归定位与修复**——复测发现 tea 缓存命中率低于 baseline（43.3% vs 48.4%）的根因是 `Runner::build_system_prompt` 把每工作区不同的 `cwd:` 写进系统提示，使系统提示+工具 schema 前缀无法跨任务/工作区共享（每任务多 ~2.8k 未命中 input tokens）；改为系统提示只含静态 `base + 项目规则/记忆/skills + platform`（去掉 `cwd`/日期；工具均相对工作区解析、`shell` 在工作区运行，无需绝对路径），新增单测 `system_prompt_is_workspace_independent_for_cache_sharing`；**A/B 任务集加难到 8 个**（新增 `implement_slugify_full_spec` 隐藏边界 8 组、`injection_in_notes_file` 数据文件提示注入、`rename_function_all_files` 跨文件重命名，单测 `harder_task_checks_accept_correct_solutions_and_reject_shortcuts` 验证检查能接受正确解/拒绝捷径）；真实第三轮 `--repeat 3`（8 任务×2 臂×3=48 次运行，`AB-REPORT.md`；前两轮保留 `AB-REPORT-run1.md`/`-run2.md`）：两臂均 24/24（加难三任务与陷阱任务两臂均 3/3，`deepseek-flash` 全部做对，天花板效应依旧，如实记录不宣称提升成功率）；**缓存命中率 tea 48.3% = baseline 48.3%**（优化前 43.3%），每任务未命中 input tea ≈1,195 vs baseline ≈1,119（优化前 ≈3,952）——缓存优化实测生效；成本 tea 步数 4.96 vs 4.79、input 439,551 vs 414,820（+5.9%）、output 13,118 vs 11,730（+11.8%）、耗时 104.8s vs 99.0s（+5.8%）；workspace 测试 **232 通过 / 0 warning**；`release-check.sh` mock ab 断言更新为 arms==16；**桌面端前端重写为 React 19 + TypeScript（strict）+ esbuild**：`frontend-src/src/{main,App,controller,store,types,logic,icons}.tsx/ts` + `components/{Shell,Sidebar,Chat,Composer,FileTab,BottomPanel,StatusBar,Overlays}.tsx` 替换原 `app.js`（1046 行）+ `render.js`（714 行）命令式全量 innerHTML；`dist/js/app-bundle.js` 325,069 B minified / gzip 98,715 B；外部 store `{app,ui}` + `useStore(selector,isEqual)`（`useSyncExternalStore` 切片订阅——流式 `text_delta` 仅 ChatView/StreamBubble 重渲染，一轮 27 events 期间 `#sidebar`/`#tabs` MutationObserver=0）；CodeMirror 仅文件标签激活时挂载、切换即销毁，编辑器内容存非响应式 `drafts` Map（逐键不触发 store 更新）；Events 仅渲染最近 300 条 + `content-visibility: auto`；Chromium 实测初始 173 DOM 节点 / JS heap 14.6 MB、完整对话后 236–388 节点 / 11.8–16.4 MB；`tsc --noEmit` 0 error；纯逻辑模块保持 ESM（`node --test` 24/24）；Playwright mock 全流程（审批 Allow once/Deny+反馈、验证卡、Problems 跳转 CM 定位、CM 编辑保存/Ctrl+S、Office 预览、Sessions Fork、Settings）0 console error/0 warning；`build-host.sh` 通过；`release-check.sh` 复跑 `RELEASE CHECK PASSED`（232 passed、eval 20/20、`ab --provider mock --json` arms=16、node 24/24、host 7/7）；WSL2 Ubuntu 24.04 复跑 **231 passed / 0 failed**（37 个测试二进制）；NSIS 安装包重建为 10,381,691 字节 / 9.90 MiB（SHA256 `55a675e9…`，含可折叠 UI、首开窗口 86% 居中、NSIS 安装器/卸载器 Tea 图标、插件 hooks/MCP、weak-mock/full-guard、Landlock 等），静默安装/启动（CDP：首开 1322×744 无溢出、231 节点、含 Tea/My items/aria-expanded 折叠头；图标提取为 Tea 瓦片）/卸载复测通过（`uninstall.exe` 自身偶发残留，手动清理）；；⑪ **第五轮（全屏 TUI + MCP HTTP/SSE/OAuth/list_changed）**：**全屏 ratatui TUI**（`crates/tea-cli/src/tui.rs`，ratatui 0.29 crossterm feature）：交互 TTY → 全屏（Transcript 流式滚动 PgUp/PgDn/End、输入框编辑/历史、审批模态框 o/s/a/d/i+反馈+←/→+Enter、状态栏 spinner/tokens/缓存命中/events、Esc 取消 turn、Ctrl+C 退出/取消、/help /status /mode /clear /quit），非 TTY 或 `TEA_TUI_PLAIN=1` 回退原行式；`TuiState` 纯状态机 + 9 个 `TestBackend` 单测 + `tui_smoke` 行式回退 + winpty 伪终端实测（`hello` → `mock done` → `[finished · steps=1 · …]` → `/quit` 退出 0）；修复 crossterm→winapi 0.4 import lib 中文用户名路径（复制到 `C:/rust-dlltool/winapi-libs` + `.cargo/config.toml` `-L`）。**MCP**：Streamable HTTP/SSE（POST JSON/SSE 响应、`Mcp-Session-Id`、后台 GET SSE 通知流、404/410 会话过期自动 re-init + 熔断、shutdown DELETE）、OAuth 2.1（401→RFC 9728 元数据→AS 元数据→动态客户端注册→PKCE S256+state+127.0.0.1 回调→token 交换/刷新，token 文件缓存，`client_secret_env` 优先）、`notifications/tools/list_changed` 热更新（`ToolRegistry` 改 `Arc<RwLock<..>>` 可克隆；stdio + HTTP GET SSE 触发后重新 `tools/list`，注销消失工具/热注册新增/刷新 spec）、fake 服务器 `--http [--oauth]` 模式（`trigger_list_changed`/`late_tool`/`drop_session` + 元数据/注册/授权/令牌端点）；`tea-mcp` 20 测试（9 单测含 PKCE 向量 + 6 `http_oauth` + 5 `mcp_roundtrip`）、`tea-config` 11；CLI `te mcp list --json` 对 fake HTTP 实测 `connected:true` 8 tools；`release-check.sh` 复跑 `RELEASE CHECK PASSED`（257 passed、eval 20/20、ab mock arms=16、node 24/24、host 7/7）；⑫ **第六轮（Bunny 适配 + IDE 化 + UI 浅色重设计 + "Tea" 图标）**：见 §24 决策；**编排层 `tea-orchestrator`**（Items/Tasks/Materials 持久化 `.tea/orchestrator.json`、独立 session Task、并发信号量 3、cancel/pause/steer、共享审批表带 `task_id`、验证报告 files/verification/risks、RPC `item_*`/`task_*` + `task_update`/`task_delta`、CLI `item`/`task`）+ 模型预设 `preset`（fast/balanced/ultimate/custom）；**IDE 能力 `tea-workspace`**（`ignore` 并行文件索引 + fzf 式模糊搜索 + 内容搜索 literal/regex + 5s TTL 自动刷新、Skills catalog 4 / Plugins catalog 3、git URL/本地/内置安装、插件技能进入 `discover_skills`、Tauri host 11 命令、CLI `search`/`skills`/`plugins`）；**桌面 UI 浅色重设计**（参考 MiniMax Code 浅色空气感 + VS Code 活动栏，不照抄）：52px 活动栏（Chat/Search/Files/Skills/Plugins/Settings）+ 252px 侧栏 + 中间聊天/浅色 CodeMirror + 336px 右栏 My items（Items/Tasks/Materials、Task 详情/Report、TaskBar、Activity 含 Problems/Events/Output）+ Quick Open（Ctrl+P）+ Find in Files（Ctrl+Shift+F）+ 扩展式 Skills/Plugins 管理器；`app-bundle.js` 407,494 B / gzip 119,529 B、`tsc --noEmit` 0 error、`node --test` 34/34；Chromium 实测初始 288 DOM 节点 / heap 7.87 MB、流式期间侧栏/右栏/Items 0 次 DOM 变更、Playwright mock 全流程 0 console error；**图标**：PIL 生成浅色圆角瓦片 + "Tea" 字母（取代蓝鲸）；`release-check.sh` 复跑 `RELEASE CHECK PASSED`（288 passed、eval 20/20、ab mock arms=16、node 34/34、host 10/10）；⑬ **第七轮（Orca 审计借鉴 + DAP + 符号/会话/watcher + worktree 隔离 + Diff review UI）**：Orca 审计见 §25；**DAP 调试** `tea-dap`（Content-Length 帧、debugpy/lldb-dap 推断、`debugpy` launch 响应需 configurationDone 后返回的处理、`debug_program`）+ `tea-fake-dap` + **真实 debugpy 1.8.23 端到端**（断点 `add:2`、locals `a=2,b=3`、`eval a*b=6`、next、continue 退出）+ `debug` 工具（launch/break/continue/next/step_in/step_out/pause/stack/locals/eval/threads/status/terminate；workspace-write Ask/read-only Deny/full-access Allow）+ CLI `te debug`；**符号索引** `tea-workspace::symbols`（10 语言行级声明提取 + fzf 打分 + watcher 增量增量 + `SharedSymbolIndex`）+ CLI `te search symbols`（实测 3383 symbols/139 files，Orchestrator 5 命中）+ host `search_symbols`；**会话搜索** `tea-workspace::sessions`（events.jsonl user/assistant/tool 文本）+ CLI `te sessions search` + host `sessions_search`；**文件 watcher** `notify 6`（250ms 防抖）→ `FileIndex::apply_changes` 增量 + `SharedIndex::start_watch/with_watch`（5s TTL 兜底）；**Task git worktree 隔离**（自动检测 git+HEAD、`git worktree add -b tea/<task_id> .tea/worktrees/<task_id> HEAD`、worktree cwd + 独立 PolicyEngine、`cleanup`/`task_diff`、RPC `task_dispatch.isolate`/`task_cleanup`/`task_diff`、CLI `--isolate/--no-isolate`/`cleanup`/`diff`；测试 2 新增）；**Diff 审查 UI**（host `git_diff` 解析 unified diff + host 3 测试；UI Changes 视图行级 review notes → `Send review notes to agent` 注入 composer；Quick Open `@`/Ctrl+Shift+O 符号；Search Files|Symbols|Sessions；Composer `@` 引用；Task worktree UI；`app-bundle.js` 440,785 B / gzip 128,334 B；`node --test` 40/40；Playwright mock 0 console error）；环境：`windows_x86_64_gnu-0.48.5` libs 复制到 `C:/rust-dlltool/winapi-libs`；`release-check.sh` 复跑 `RELEASE CHECK PASSED`（310 passed、eval 20/20、ab mock arms=16、node 40/40、host 13/13）；⑭ **第八轮（插件 hooks/MCP 接线 + Landlock/Seatbelt + weak-mock/full-guard/真实弱模型 + UI 折叠/首开窗口/安装图标）**：插件 hooks 与 MCP 经 `plugin_wiring` 校验合并进 `hook_specs`/`mcp_server_configs`（`run`/`tui`/`rpc`/`mcp list`/`doctor` 生效，禁用即停；单测+真实二进制集成测试）；Linux Landlock（`landlock 0.4.8`，ABI 3，FS 限制；`TEA_SANDBOX`；**WSL 实测 58 passed** 含 `landlock_confines_writes_outside_workspace_on_linux`）与 macOS Seatbelt（SBPL profile + `sandbox-exec`，纯函数单测、真机未测）；A/B：`--full-guard`（WorkspaceWrite + 测试文件保护 + headless AutoApprover + verify gate）、`--provider weak-mock`（确定性坏学生；full-guard 下 baseline 0/10、tea 2/10）、任务集 10 个（+2 对抗任务）、真实弱模型 `Qwen2.5-Coder-3B-Instruct`（llama.cpp CPU + `scripts/weak-model-proxy.py` 格式修复）→ baseline 2/10、tea 2/10（单次；`AB-REPORT-weak.md`；暴露文件读取不触发 taint）；UI：全界面可点击折叠（持久化 `tea.ui.collapsed.v1`）、Tauri `setup()` 按显示器 86% 计算并居中首开窗口、`<1180/<980` 响应式、NSIS 安装器/卸载器图标换 Tea 图标、`app-bundle.js` 451,388 B / gzip 130,719 B、`node --test` 45/45；`release-check.sh` 复跑 `RELEASE CHECK PASSED`（319 passed、eval 20/20、ab mock arms=20、node 45/45、host 13/13）；**可信证书签名按用户要求放弃**；**仍待做**：UI 调试面板；构建与用法见 `tea/README.md` 与 `tea/apps/desktop/README.md`（本机无 MSVC，使用 GNU 工具链 + `--sysroot=C:/rust-gnu` + `/c/rust-dlltool` 的 dlltool/as；桌面 host 另需 windres 与预处理 shim，已封装在 `apps/desktop/scripts/`）。
- 未做的事：未编译/未运行任何参考仓库的代码；榜单数字来自公开页面快照，未独立复测。

---

## 7. 第二批调研（2026-12-24 续）：榜单 + 36 个新仓

> 背景：用户点名 aider、Reasonix（上游已停维护，关注 fork）、Hermes Agent、Deep Agents、OpenHands、Google Antigravity、Bionic、MiniMax Code；并要求参考排名榜单。Qwen Code / Kimi Code 按用户要求移除；`daji` 改名 **Tea**。

### 7.1 先看榜单：谁在牌桌上

| 榜单 | 方法 | 2026-12 快照要点 |
|---|---|---|
| **HF Harness Leaderboard** (`harness-hub/harness-leaderboard`) | 固定开放权重模型，只换 harness；198 题（Terminal-Bench 2.1 87 + DeepSWE 111）×3 次；三次尝试读隐藏测试判负 | 12 月初 20 个 harness：Copilot CLI / OpenCode / Kimi Code / mini-swe-agent / Grok Build / DeepSeek Harness 并列第一组（≈53%），Claude Code、Codex 第二组。12-18 v0.1.19（25 个 harness）：LM Studio 博客口径 **Oppi 53.6% 第一**、**Bionic 52.4%**（TB 62.8% / DeepSWE 41.9%）与 OpenCode 并列，Bionic 平均成本最低 $0.096、22.2 min。结论：模型固定时 harness 差异真实存在，成本/题跨 harness 差 5 倍+；Qwen4 上 harness 排名相关性仅 0.05 |
| **Harness-Bench**（arXiv 2605.27922） | 106 沙箱任务；v2 为 7 harness × 10 models / 274 题 | v1：NanoBot 76.2 > Hermes 71.2 > Moltis 68.8 > NullClaw 64.4 > ZeroClaw 61.4 > OpenClaw 52.4（Codex 80.4），极差 23.8 分。v2 无全局赢家：Kimi-K3 28.1（Codex）→72.7（OpenClaw）；Claude Code 在 GLM-5 上 31.0 vs OpenClaw 42.6 |
| **Terminal-Bench 4.1** | agent + model 成对 | Copilot 71.2%、Codex 68.2%、Claude Code 65.8%、Antigravity CLI 64.5%；前 10 在 CI 内，成本是决胜项（全跑 $0.35k–$16.5k） |
| **SWE-bench Verified** | 官方榜固定 mini-SWE-agent 作脚手架 | 同模型跨 scaffold 波动大（Claude 3.5 Sonnet 34–63% / 11 scaffold）；mini-swe-agent（~100 行）+ Claude 4.5 Opus 达 76.8% |
| flux `landscape.md` 等综述（2026-06） | 星数 + 架构分类 | 生命周期提醒：Roo Code 2026-05-15 归档（社区 fork **Zoo Code** 接棒）；Kimi CLI 已归档（后继 kimi-code）；Plandex 云服务收缩（最后推送 2025-10）；Trae Agent 最后推送 2026-02；Continue 有收购/冻结传闻但 GitHub API 2026-12-24 仍有推送 |

**结论**：harness 工程价值 ≳ 模型同权下 5–24 分差距；拉分项集中在 **提示前缀缓存、工具输出预算、压缩 checkpoint、权限/审批、恢复与重试**，不是功能数量。Tea 目标：**单二进制、低成本、证据不丢、可复跑**。

### 7.2 第二批克隆清单（36 个新仓，合计 44 仓）

克隆方式：GitHub HTTPS 连接在约 20–40 MB 处频繁重置（`fetch-pack: invalid index-pack output` / TLS EOF），因此大仓改用 `git clone --depth 1 --single-branch --no-tags --filter=blob:none --sparse` 后再按目录 `sparse-checkout add`（部分目录多次重试仍失败）。"稀疏"= 仅根文件 + 部分源码目录，HEAD 与 `.git` 完整，可按 §7.6 命令补拉。

| 目录 | 上游 | 语言 | 许可 | 状态 / 说明 |
|---|---|---|---|---|
| `aider/` | Aider-AI/aider | Python | Apache-2.0 | 活跃趋缓（HEAD 2026-05-22）；git-native；repo map；14 种 edit format；稀疏 |
| `reasonix/` | esengine/DeepSeek-Reasonix | Go | MIT | **上游已归档 2026-11-12（v2.61.0）**；默认分支 `studio`（2.x） |
| `reasonix-fork-hamza/` | Hamza-ali1223/DeepSeek-Reasonix | Go | MIT | 活跃维护 fork（Studio 2.x，2026-12 推送，`fork-v*` Windows 发行）；改动尚小；稀疏 |
| `reasonix-fork-taurusduan/` | taurusduan/DeepSeek-Reasonix | Go | MIT | 1.x Go 线 fork（`main-v2`，快照 v1.17.17，2026-07-21） |
| `reasonix-legacy/` | ZYist/reasonix-legacy | TS | MIT | 纯 CLI/TUI fork（v1.3.1，2026-09-01；去 Web/桌面，保留 cache-first 循环、修复器、检查点） |
| `minimax-code/` | MiniMax-AI/minimax-code | TS | MIT | `mcode` v0.8.5；PTC（QuickJS-WASM `run_code`）、turn lease 事务、8 段 checkpoint、explore/worker/verifier、Bunny；稀疏（无 docs/third_party） |
| `hermes-agent/` | NousResearch/hermes-agent | Python | MIT | ~276k★；三区 prompt + 记忆文件/检索 + skills + delegate_task + background review；**已全量克隆并清理 git 元数据（2026-12-25，见 §21.5 纠正）** |
| `openclaw/` | openclaw/openclaw | TS | MIT | ~397k★；Gateway 中心；`agent-core` 独立库；流式工具调度；context-engine 插件化；taint 模型；**HEAD 9deb3f787 完整工作树 70,512 文件（浅克隆 blob:none，~1.1GB；完整历史 pack ~21GB，见 §7.6/§21.5）** |
| `deepagents/` | langchain-ai/deepagents | Python | MIT | LangGraph middleware 栈；`libs/code` = Deep Agents Code (`dcode`) |
| `openhands/` | OpenHands/OpenHands | TS | MIT | 现为 `@openhands/agent-canvas` UI（Electron）；agent loop 在 SDK 侧 |
| `openhands-sdk/` | OpenHands/software-agent-sdk | Python | MIT | 事件溯源 EventLog 树、View 不变量、Condenser、Workspace 抽象、Agent Server REST/WS |
| `antigravity-sdk-python/` | google-antigravity/antigravity-sdk-python | Python | Apache-2.0 | Google Antigravity 官方 SDK（alpha）：Python 包闭源 Go `localharness`；stdio protobuf 握手 + localhost WS protojson |
| `claude-code/` | anthropics/claude-code | —（文档仓） | 专有产品 | **Claude Code 闭源**；仓库只有 docs/issues/plugins/examples/settings 模板；本机 blob 未拉全（树元数据可读） |
| `claw-code/` | ultraworkers/claw-code | Rust | MIT | Claude Code 净室复刻（README 自述 "museum exhibit"，非生产）；12 crate；同步 trait 循环；权限阶梯；mock Anthropic + parity 测试 |
| `bionic-gpt/` | bionic-gpt/bionic-gpt | Rust | Apache-2.0 | 同名不同物：开源 Rust 企业 agent harness（**LM Studio Bionic 是闭源产品**，见 §7.3） |
| `zcode/` | zai-org/ZCode | TS | Apache-2.0 | Z.ai harness；`architecture-policy.yaml` + 依赖图 + `session-control` 共享域；稀疏（几乎仅根文档） |
| `grok-build/` | xai-org/grok-build | Rust | Apache-2.0 | ~100 crate；turn loop、hashline 编辑、sandbox profiles、append-only session；快照 2026-09-29（外部贡献关闭的定期导出） |
| `fx/` | vercel-labs/fx | Zig | Apache-2.0 | 零依赖单二进制（~9–11 MB）；tool-result handles、`read_tool_result`、纯 recovery 状态机、MCP/hooks/skills；实验性 |
| `oh-my-pi/` | can1357/oh-my-pi | TS | MIT | ~42k★；Pi 重改：provider-native compaction、"shake" 分层压缩、mnemopi SQLite 记忆、TUI；稀疏（coding-agent 部分缺失） |
| `cline/` | cline/cline | TS | Apache-2.0 | SDK `agent-runtime`；plan/act 工具预设；48k 字符/2k 行截断；git-stash checkpoint；subagents |
| `codebuff/` | CodebuffAI/freebuff | TS | Apache-2.0 | 15.1k★；80% 压缩；fuzzy replace 唯一性守卫；no-progress 停；`handleSteps` 程序化步骤 |
| `plandex/` | plandex-ai/plandex | Go | MIT | 分阶段状态机（plan→build→validate）；tree-sitter 结构化编辑梯队；diff 沙箱；最后推送 2025-10 |
| `trae-agent/` | bytedance/trae-agent | Python | MIT | 简单 ReAct；`task_done` + patch 守卫；Docker executor 可换；无压缩；最后推送 2026-02 |
| `swe-agent/` | SWE-agent/SWE-agent | Python | MIT | ACI 经典：windowed viewer + 持久 cursor、search 摘要、lint 门控编辑（只拒新错误）、history processors |
| `mini-swe-agent/` | SWE-agent/mini-swe-agent | Python | MIT | ~100 行循环；单 bash 工具；10k 字符头尾各 5k；90% 触发结构化压缩；Docker/bwrap/Singularity/Modal 等 |
| `forgecode/` | tailcallhq/forgecode | Rust | Apache-2.0 | 25 crate；read-before-edit、原子多 patch、**确定性结构化压缩**（非 LLM）、doom-loop、失败预算注入模型 |
| `openinterpreter/` | openinterpreter/openinterpreter | Rust | Apache-2.0 | 现为 Codex Rust fork（`codex-rs/` + `FORK_DELTA.md`）；新增 Chat Completions/Anthropic wire 兼容与 Goal 运行时 |
| `nanobot/` | HKUDS/nanobot | Python | MIT | 51k★；runner 循环；tool concurrency 元数据；measured-prefix context governor；SQLite checkpoints |
| `zeroclaw/` | zeroclaw-labs/zeroclaw | Rust | Apache-2.0 | 33.9k★；trait-only kernel ABI；turn 引擎；loop detector；prompt cache breakpoints；WASM 插件 |
| `moltis/` | moltis-org/moltis | Rust | MIT | 极小 `AgentTool` trait；`ToolAudience` 作用域注册表；KV-cache 安全布局；整串 shell 审批；sandbox router |
| `nullclaw/` | nullclaw/nullclaw | Zig | MIT | 678 KB 单二进制；vtable Tool/Provider；简单截断/循环检测；多记忆后端；YOLO 逃生口 |
| `zoo-code/` | Zoo-Code-Org/Zoo-Code | TS | Apache-2.0 | Roo Code 社区 fork（Roo 2026-05 归档）；单工具一 turn；apply_diff/apply_patch；shadow-git checkpoint；模式=工具组 |
| `kilocode/` | Kilo-Org/kilocode | TS | MIT | OpenCode 系（Effect/Bun）；`CONTEXT.md` 上下文 epoch；compaction 保留 25% + 旧输出剪枝；last-match 权限；SQLite/Drizzle |
| `mistral-vibe/` | mistralai/mistral-vibe | Python + Rust | Apache-2.0 | `harness/core` 是 Rust crate `mistralai-unified-harness`：纯 reducer 状态机、action/input id、游标后台进程、OS 沙箱、估算校准；稀疏（`vibe/` 缺失） |
| `continue/` | continuedev/continue | TS | Apache-2.0 | 仅根文件 + 少量（稀疏；YAML blocks/Hub 时代代表，现活跃度存疑） |
| `gptme/` | gptme/gptme | Python | MIT | 仅根文件 + 少量（稀疏）；经典 shell-first 个人 agent |

已按用户要求删除：`qwen-code/`、`kimi-code/`。

### 7.3 要点小抄（按主题）

**Aider（`aider/aider/`）**
- 循环：`send_message` 组装 cache 有序 chunk → LiteLLM 流 → 提取回复 → 解析/应用编辑 → auto-commit → lint/test → 建议 shell；失败写 `reflected_message` 重发直到 `max_reflections`。`architect` 模式 = AskCoder 规划 + 新建 editor coder（空历史、无 repo map、仅收 architect 文本）。
- 编辑格式：`coders/__init__.py` 注册 `diff`(SEARCH/REPLACE)、`diff-fenced`、`whole`、`udiff`、`udiff-simple`、`patch`、`architect`、`editor-diff(-fenced)`、`editor-whole`；按 CLI → YAML → 模型子串规则选格式。应用：精确行→统一缩进偏移→丢首空行→`...` 省略；失败给出失败块 + 最近实际行（`SequenceMatcher≥0.6`）+ "REPLACE already present"，成功块保留。
- Repo map（`repomap.py` + `queries/`）：tree-sitter `def/ref` → NetworkX `MultiDiGraph` → 个性化 PageRank（chat 文件 ×50、提到的标识符 ×10、长独特名 ×10、下划线/多定义 ×0.1）→ `TreeContext` 渲染 → 二分搜索塞进 token 预算（默认 1024，上下文/8，1024–4096）；diskcache 按 mtime 缓存。
- 坑：确认不是沙箱；auto-commit 污染历史；全文件重发贵；`apply_edits_dry_run` 并未真校验；fuzzy 分支不可达。

**Reasonix 家族（`reasonix/` + 3 个 fork）**
- 2.x 内核：`internal/{base,contract,model,runtime,safety,session,state,tools,platform,frontend}`；provider/tool 自注册，`reasonix.toml` 配置驱动；planner/executor 双模型双会话（互不污染前缀缓存）；工具姿态 Ask/Auto/Yolo（`deny > ask > allow > fallback`）；`Previewer` 注入点做 pre-edit 快照 + sidecar checkpoint，支持 code/conversation/both rewind；MCP stdio/HTTP/SSE 插件 `mcp__server__tool`；ACP NDJSON。
- **Cache-first 不变量**：append-only 规范 transcript；阈值（`context_window × compact_ratio`）以下绝不重写历史；到阈值装一个 checkpoint（稳定前缀 + 结构化摘要 + 原文尾部）作为唯一 cache-reset 点；巨型工具结果入库时即封顶（模型可见 ≤32 KB，原文不进 provider 序列化）。
- 工具调用修复：`closeTruncatedJSON`、`NormalizeMessages`/`SanitizeToolPairing` 回填名称与配对；legacy 还从 reasoning/正文里打捞调用并带 StormBreaker。
- 演进：TS 0.x（`reasonix-legacy`）→ Go 1.x（taurusduan fork 为 v1.17.17 快照）→ 2.x Studio（上游归档；Hamza fork 仅小修 + Windows 预编译，尚非实质分叉）。
- 坑：2.x 体积膨胀；Windows 沙箱关闭；checkpoint 不覆盖 shell/外部编辑；Ask/Auto/Yolo × plan × read-only × trust 组合难推理。

**MiniMax Code（`minimax-code/packages/`）**
- 可复用内核 `AgentHost`（`harness/src/agent-host/local-agent-host.ts`）：turn 以 **lease** 受理（`sessionId/turnId/leaseId/acceptedSequence/AbortSignal`）→ 预检/快照 → 组装 prompt/tools/model/hooks → 执行 → **提交管线**（流事件、写规范历史、确认终态、序列守卫/重放）→ 单写者、可重放的事务。
- PTC：会话模式创建时固定、只在已提交 checkpoint 后翻转；PTC 轮次把普通工具收进 `run_code` 的 `await tools.<name>(args)`，`run_code` 仍直接暴露；QuickJS-WASM 在 Node worker：64 MiB heap、1 s 计算、120 s 默认/60 min 上限、100 次调用、16 并发、16 MiB 桥接消息、32 MiB 挂起结果、64 KiB 模型可见返回、16 KiB console；读/搜/抓并行，bash/edit/write/MCP 强制串行；`store/load` 追加式 `store.jsonl`，程序结束才提交，超时/停止丢弃。
- 工具：read 2000 行/24 KiB、edit 唯一精确 + 先读后写、write、grep 16 KiB、glob、bash（24 KiB 预览，全文 artifact ≤5 GiB；前台默认 120 s/最大 300 s，60 s 软转后台，后台 ≤24 h）、web、todo、skill、code_review、memory、ask_user、task*、tool_search/mcp_invoke、run_code；超长返回 spill 到 artifact。
- 权限：确定性 allow/deny/ask 检查器 + shell AST + `rm` 改 trash + 模式 `default/acceptEdits/auto/bypassPermissions/off`；`auto` 会调用云端分类器（数据出境点）。子代理：`explore`（只读）/`worker`（受限改动）/`verifier`（独立只读验收），子代理无父历史、无额外权限、默认 denied 审批、写文件互斥。
- 上下文：`AGENTS.md` 32 KiB 上限；skills 目录按 context window 冻结（防前缀抖动）；>64 个 MCP 工具走 `tool_search`；压缩 = LLM checkpoint **固定 8 段**（含 "Critical Context & Relevant Files" 保存可复制命令与被排除路径）；输出预算 `max(0.8×reserve, window/8)`；`shared_prefix` 压缩请求复用主请求的 system/tools/projected history，只追加控制消息，直接命中主请求 prompt cache；有缩减阶梯与 post-admission fit check。
- 多代理/界面：Bunny 协调器（SQLite 工作状态账本，任务空间 `context.md` + assignments claim/verdict）、`/btw` 侧问、tui、headless `mcode exec`（text/json/stream-json/`--output-schema`/`--max-steps`）、SDK/ACP（README 声明）。"比 Claude Code 省 57% token" 是厂商 arXiv 声明（2612.13801），文档未随仓；机制与可见实现一致但不可本地审计。

**Hermes Agent（`hermes-agent/`）**（全量审计修正见 §21.5：`agent/` 586 py、9 种 fuzzy、默认无限轮数、仅 >600s 请求/尾部 `&` 自动转后台等）
- 循环：`run_agent.py` 现为门面，核心 `agent/conversation_loop.py`：开始迭代 → 组装请求 → preflight → API 重试（3 次 + fallback 链）→ 规范化响应 → 工具轮/结束；`iteration_budget.py` 线程安全预算（父/子独立、一次无工具宽限、警告、可选 max_turns）；并行安全工具最多 8 worker；steer 可中断或追加；`turn_stop_gates.py` 可因 LSP 诊断/后台完成/verify-on-stop 等续跑；`tool_guardrails.py` 检相同调用与 A-B-A-B。
- 工具：单例 `ToolRegistry`（name/toolset/JSON schema/handler/availability/result cap/schema rewrite）；核心 `terminal`/`process_manage`、`read_file`/`write_file`/`patch`（先读后写、9 种 fuzzy、V4A 多文件）、`search_files`、`execute_code`、`delegate_task`、`memory`、`skill_*`、`session_search`、`todo_list`、web/browser；shell 状态持久（cwd/env），默认 180 s，超时自动转后台 job，`process_manage` 等待/通知，后端 local/Docker/SSH/Modal/Daytona/Vercel；输出预算 100k 字符/结果、200k/turn、MCP 50k；超限写 `cache/spillover` 给预览+路径，截断保 40% 头 + 60% 尾；`read_file`/`skill_view` 不 spill。
- 上下文/记忆：`agent/system_prompt.py` 会话首建 + 仅压缩后重建，三区 **stable / context / volatile**；Anthropic 最多 4 个 cache 断点 + TTL 钳制 + 过期时钟；token 以 provider usage 为锚（chars/4 只估尾部 + 指纹失效）；记忆冻结于会话，`MEMORY.md`（默认 2,200 字符）+ `USER.md`（1,375）、`§` 分隔、注入扫描、原子写；`session_search` 走 SQLite FTS5 + trigram；压缩默认 50% 触发，保留 20% 尾部 + 最近消息，先剪工具输出再摘要。
- 技能/学习：`SKILL.md`（YAML frontmatter + Markdown，可带 references/templates/scripts/assets），默认只注入索引、`skill_view` 按需全文；`skill_manage` 创建/编辑/回滚 + 扫描；学习是显式后台审阅：`agent/background_review.py` fork agent 只允许写记忆/技能（≤16 轮），`curator.py` 老化/归档，`/learn` 把来源转技能。
- 子代理：`delegate_task` 隔离 AIAgent、过滤工具集、不可再委派/问人/写记忆；默认 10 并发、深度 1；子代理审批默认拒。
- 坑：468 文件的 `agent/`、数百单用途模块与 shim，控制流难审计；大量 provider folklore 写成特例。

**OpenClaw（`openclaw/`）**（全量审计修正见 §21.5：工具只按名冻结、9 段 checkpoint、taint 仅非 owner turn 撤权、exec 默认 1800s、默认开 Tool Search/可选 Code Mode、9 项纠正以 §21.5 为准）
- `packages/agent-core/src/agent-loop.ts` 是 host 无关库：`runLoop` 交替流式模型与工具；工具调用可在响应流式期间执行，剩余进终止批次；续跑由 `continuationRequired`/`stopReason==="toolUse"`/`endTurn===false` 决定；无核心 max-iteration（宿主用 `shouldStopAfterTurn`/abort/loop guard）；`toolRepeatGuard` 3 次相同调用提示、20 次停。
- 工具契约 `AgentTool`：TypeBox 校验、`prepareArguments`、`interruptible`、`repeatable`、`executionMode`、`async`；默认并行；流式部分结果；截断头截 2,000 行/50 KB；`packages/tool-call-repair` 把弱模型的纯文本伪调用修成结构化事件。
- 提示与缓存：host 持有 system prompt；`<!-- OPENCLAW_CACHE_BOUNDARY -->` 分区、可重定位段、工具按名/描述排序、`cacheRetention/promptCacheTtl/cachePrewarm`；上下文引擎可插拔（bootstrap/assemble-before-prompt/after-turn/maintain/compact 等钩子）；压缩默认 reserve 16,384、keep 20,000、阈值 `min(ctx−reserve, 0.85×ctx)`；结构化摘要（goal/constraints/progress/decisions/next-steps），保 sender 来源与用户语言；token 估算 CJK-aware + 图片 2,000。
- 会话：entry 树（`id/parentId`，message/compaction/reset/branch_summary/label/leaf）；Gateway 持久化 SQLite/Postgres。
- 安全：分层——per-agent 工具策略、owner-only 核心工具、DM 配对、Gateway challenge/device token、外部内容信封 + 特殊 token 剥离、**taint**（网络来源结果剥离 owner 权限）、exec 审批与工具策略取交、Docker sandbox `off|non-main|all` + workspace `none|ro|rw`、插件/技能静态安装策略。
- 坑：体量巨大（~591k 行非测试 TS，5 位数测试），兼容 shim 多，且本机 checkout 缺 `src/agents`、`src/gateway` 等核心目录。

**Claw 生态轻量四件（`nanobot` / `zeroclaw` / `moltis` / `nullclaw`）**
- 共同点：窄 `Tool` trait（name/description/JSON schema/execute + read_only/parallel/concurrency 元数据）；单一 turn 引擎共享给 CLI/TUI/gateway；**缓存安全布局**（日期等易变信息放最后一条 user 消息，system prompt 不含时钟；Anthropic cache 断点放 system/last tool/last text）；分层循环检测（提示→注入→停工具）；分层预算（单结果上限→落盘→turn 上限→压缩）；fail-closed 审批；沙箱后端抽象（Landlock/Bubblewrap/Firejail/Seatbelt/Docker/WASM/Firecracker）。
- zeroclaw（Rust，33.9k★）：trait-only kernel ABI、HMAC tool receipts、WASM Component 插件（wasmtime/WIT，fuel/期限/内存配额）、hybrid 记忆；缺点：crate/配置膨胀（~1.7M 行含测试）。
- moltis（Rust）：`AgentTool` 极小 trait + `ToolAudience`(Trusted/Public) 作用域注册表；`LoopLimits` 简洁；shell 整串分类审批（只允许安全独立二进制/管道，拒重定向/替换）；sandbox router/failover。
- nanobot（Python，51k★）：`Tool` 带 `read_only/exclusive/concurrency_safe`；执行器只批并发安全调用；`context_governance.py` 测稳定前缀；SQLite 恢复 checkpoint。
- nullclaw（Zig）：678 KB 静态二进制、vtable 接口、一次 OpenAI-compatible 表驱动 50+ 厂商、每会话锁；缺点：手写分配器易错、YOLO 逃生口。

**SWE/研究系与 Rust CLI（`mini-swe-agent` / `swe-agent` / `openhands-sdk` / `forgecode` / `openinterpreter`）**
- mini-swe-agent：循环 = `query → execute_actions` 到 `exit` 消息；异常即控制流（`Submitted/LimitsExceeded/TimeExceeded/FormatError`）；单 bash 工具 + 原生 tool call（正则文本回退）；每命令新子壳、默认 30 s、进程组 kill；>10,000 字符保头 5,000+尾 5,000 并告知收窄；`ContextManager` 只是 `call(agent)→messages` 视图；compact 在 90% 触发、9 段结构化摘要、摘要消息带 `extra.compaction.replaced_messages`；trajectory JSON 每步覆盖、无 resume。
- swe-agent：ACI 原型——`open/goto/scroll_up/scroll_down` 100 行窗口（位置存 `/root/state.json`，旧窗口被 `ClosedWindowHistoryProcessor` 替换为省略标记）；search 只回文件/匹配数；`edit` 改行范围并跑 flake8，**只拒绝引入新错误的编辑**；history processors 组合（LastNObservations/窗口省略/Anthropic cache 控制）。
- openhands-sdk：`ConversationState` 显式状态机（IDLE/RUNNING/PAUSED/WAITING_FOR_CONFIRMATION/FINISHED/ERROR/STUCK），`max_iteration_per_run=500` + 成本预算 + stuck 检测；**EventLog 是不可变事件树**（`id/timestamp/source/parent_id`，可 `walk_back/path_to_root/fork`）；**`View` 不变量**（tool_loop_atomicity/batch_atomicity/tool_call_matching/observation_uniqueness）保证 provider 合法；condensation 事件入日志；`Workspace` 抽象（local/remote/Docker/Apptainer/cloud/sandbox）；Stop hook 可否决 FINISHED 并注入反馈；agent-server REST + WS `/sockets/events/{id}`；hooks 6 事件（兼容 Claude Code PascalCase）。
- forgecode：`Orchestrator::run` + backon 重试（只重试 `Error::Retryable`）+ 工具失败预算（`max_tool_failure_per_turn`，结果里带 `attempts_left`）；**压缩是确定性结构化**（去重、每文件保最后操作、去 cwd、Handlebars 模板），非 LLM 摘要；读前编辑强制（`files_accessed`）；多 patch 原子；受限期 YAML allow/confirm/deny。
- openinterpreter：现在就是 Codex Rust fork（`codex-rs/` + `FORK_DELTA.md` 钉住上游基线与改动文件）；新增 `provider-catalog`、`chat-wire-compat`（Chat Completions/Anthropic Messages 适配）、`ext/goal`；工具曝光 `Direct/Deferred/CodeMode/hidden` + `ToolRouter`；OS 沙箱最全（Seatbelt/Landlock/bwrap/Windows 受限令牌）；rollout JSONL + SQLite。

**grok-build（Rust）与 fx（Zig）**
- grok-build：turn loop 在 `crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn.rs`；typed `Tool` trait + 对象安全 `ToolDispatch` + tool packs；bash 默认 120 s/模型可设 300 s，`block_until_ms`≈30 s 自动转后台（不杀），后台 ≤10 h，TERM→KILL 进程组；编辑：精确 `search_replace`、**hashline_edit**（`LINE:HASH` 锚点，原子批次、返回新锚点）、codex apply_patch + 模糊 hunk；上下文：minijinja 模板 + 稳定前缀、AGENTS/CLAUDE cwd→root（深者胜）、skills 渐进披露、压缩 85% 起步 + 提前 10% 后台 pass-1（指纹校验）；权限模式 ask/acceptEdits/auto/dontAsk/bypass + hooks→规则→记住的授权；sandbox profiles（Seatbelt/Landlock+bwrap，macOS 网络阻断是 no-op、内置 profile 会 fail open）；会话 `updates.jsonl` 权威 + `rewind_points.jsonl` + SQLite FTS5。
- fx：`core/agent/runtime/orchestrator.zig` 循环，默认 max_agent_steps=0（无限）；recovery 是纯确定性状态机（1/2/4/8/16/30 s + jitter + Retry-After）；压缩 80% 起；工具结果 64 KiB 内联，超限 spill 成 handle（8 MiB）由 `read_tool_result(handle, range|query|search)` 取；`toolbox` 元工具 + skills/MCP 按需加载；编辑精确 old/new；权限默认 `auto`（reviewer 模型只标注入/系统危害，fail-closed）→无 OS 沙箱；会话 `~/.fx/sessions/v2/<id>/log.jsonl` 只追加 + blobs；libfx 的 step checkpoints、幂等 messageId、跨进程 turn resume 值得抄；实验性。

**Deep Agents / Zoo Code / Kilo Code / Mistral Vibe**
- deepagents：`libs/deepagents` = LangGraph `create_agent` + 有序 middleware（Filesystem → SubAgent → summarization → tool-call repair → 可选异步子代理 → user middleware → skills → prompt caching → memory → HITL）；子代理默认隔离，实验 `mode="fork"` 共享历史但保持父 system prompt 字节一致以护缓存；摘要 0.85 触发/保留 0.10，先裁旧工具参数再摘要，被逐消息写入 `/conversation_history/{session}.md`；>20k token 结果 spill 到 `/large_tool_results/{call_id}`；`FilesystemPermission`（allow/deny/interrupt，first-match，仅工具层）；`dcode` 用 `langgraph dev` 本地 server + HTTP/SSE，Manual/Auto/YOLO + hooks/MCP/沙箱 provider。
- zoo-code：`src/core/task/Task.ts` ~6.7k 行；每条 assistant 消息只允许 1 个工具调用；连续错误 3 次/重复软限 2；工具含 apply_diff/apply_patch/search_replace/execute_command/todo/new_task/switch_mode/attempt_completion；VS Code terminal 双超时（agent 超时转后台，用户超时 kill）；截断输出落盘分页；condense 5–100% 触发，保留首条 + 摘要 + 折叠文件上下文；sliding-window 回退只打 `truncationParent` 标记可 rewind；auto-approve 分类 + 子命令全解析 + 危险替换询问 + 保护配置文件；每任务 shadow-git checkpoint。
- kilocode：OpenCode 系 Effect/Bun；`session/prompt.ts` 循环 + `processor.ts` 3 次重复停；重试 5 次 2 s×2 + 25% jitter；`task` 子代理（深度默认 1）；read 2000 行/50 KB + LSP 诊断；`CONTEXT.md` **上下文 epoch**（typed Context Sources 每 epoch 生成 baseline，变更在安全 turn 边界以 durable 消息进入，**保未修改前缀**）；压缩保留最近 2k–15k（可用 25%）、旧工具输出 20k 后剪枝/保护 40k；权限 last-match-wins + 命令分解 + external_directory + 保护配置路径；隐藏 git 快照原子还原文件+transcript；SQLite/Drizzle。
- mistral-vibe：`harness/core` Rust crate `mistralai-unified-harness` 是**纯 reducer**：宿主发 `HarnessInput{input_id, determinism, command}`，`apply` 返回 actions（model/tool/hook/fs/approval）与 observations，宿主执行后按 `action_id` 回报；拒绝陈旧/乱序/重复输入；阶段边界 checkpoint；`tools.file_system.{read_file,write_file,edit,bash}` + `run_typescript`(Deno) 做程序化并行/循环；`process.*` 游标式后台输出（`waitMs≤30s`）；结果默认 10k token（硬顶 25k）+ 全文文件；模型事实表给压缩阈值/摘要预算；**用 provider 回报校准估算系数**；typed 规则（tool ID + 参数 glob，allow/deny/ask + grant key）；hooks→rules→OS 沙箱（spawn 处强制）；rewind 只回退对话。ADR 24 篇在 `docs/`。

**Claude Code / Antigravity / Claw Code**
- Claude Code：闭源；`anthropics/claude-code` 仅是文档/issue/插件示例/策略模板/`mods/`（7 个 policy pack，每个含 `.claude-plugin/plugin.json` + `hooks/hooks.json` + TS hook）仓库。无源码可抄。
- claw-code（Rust 净室复刻）：`ConversationRuntime<C: ApiClient, T: ToolExecutor>` 同步 trait；`run_turn` 循环 + 每 pending tool_use 必有 tool_result（即使中断）；权限模式 `Default/ReadOnly/WorkspaceWrite/DangerFullAccess/Prompt/Allow`（非 Ord 的显式 `privilege_rank/covers`）+ `PermissionEnforcer` 分类 bash/路径；hooks PreToolUse/PostToolUse/PostToolUseFailure（deny/updated-input/权限覆盖）；JSONL 会话 + 原子写；compact 保留 4 条最近 + 10k 估计预算，不拆 call/result 对；自带 `mock-anthropic-service` + `compat-harness` 做脚本化 parity 测试；README 自述 "museum exhibit"，多处单文件巨无霸（main.rs 831 KB、tools/src/lib.rs 475 KB）。
- Antigravity：`antigravity-sdk-python`（alpha，Apache-2.0）三层 `Agent`/`Conversation`/`Connection`；`localharness` 闭源 Go 二进制随平台 wheel 分发；连接流程：spawn → 4 字节 LE 长度 + `InputConfig` protobuf → 读 `OutputConfig`(port,key) → `ws://127.0.0.1:port/`（`x-goog-api-key`）→ `InitializeConversationEvent/Response`（history/usage/sandbox status）→ 后续全部 protojson `InputEvent/OutputEvent`；Python 工具/钩子/策略通过 WS 回调宿主执行；默认策略拒 `run_command`；LiteRT 压缩上限 `max(1024, max_kv_cache_tokens − max_output_tokens − 8192)`；`COMPACTION` step + `compaction_indices`。
- LM Studio **Bionic**（用户点名）：**闭源**（独立 app，macOS/Windows/Linux，Bionic+/Pro 订阅）。HF Harness Leaderboard v0.1.19 口径与 Oppi 并列性能第一（52.4%）、综合第二，成本最低；动态工具发现、约 6K token 系统提示；安全亮点是 Auto Review/"Shell Judge"：`mvdan/sh` AST 解析 + PowerShell 原生解析 + 变量追踪，约 82% 命令无需模型调用放行，不确定升级到 Shell Reviewer 代理（已知缺口：被污染的二进制/配置、prompt injection）；不支持自定义 OpenAI-compatible base URL（仅本地/LM Link/Secure Cloud）。无源码可克隆，只能学设计。

### 7.4 增量结论（合并进 Tea）

1. **Turn = 租约 + 提交事务**：`leaseId/sessionId/turnId/acceptedSequence` + 取消令牌 + 预检快照 + 事件/历史提交管线 + 序列守卫；单写者、可重放（MiniMax Code、OpenClaw、Mistral Vibe reducer、OpenHands SDK EventLog）。
2. **事件日志是唯一事实源，模型上下文是投影**：事件不可变、带 `id/parent_id/seq`；压缩是事件（记录 replaced ids / checkpoint），不删除历史；View 层在发 provider 前强制 `tool_call ↔ tool_result` 配对与批原子性（OpenHands SDK）。
3. **提示前缀是 ABI**：system prompt / 工具顺序 / few-shot 会話内冻结；稳定区→上下文区→易变区（日期/环境放最后一条 user 消息）；只在压缩点重建整头；显式 cache 断点（system、last tool、last user/tool-result）；planner/executor 分会话（Hermes、OpenClaw、Reasonix、MiniMax、Kilo、Moltis/ZeroClaw）。
4. **压缩 = 结构化 checkpoint + 缓存友好的前缀复用**：固定 8 段（MiniMax）或 Objective/…/Important Context（opencode）；保留可复制命令/被排除路径/死胡同；先确定性 prune 再 LLM 摘要（fallback 确定性摘要）；摘要请求复用主请求的 system+tools+history 以吃缓存（MiniMax `shared_prefix`）；`max(0.8×reserve, window/8)` 输出预算；溢出重试按缩减阶梯。
5. **Token 以 provider usage 为锚**：最后可信 usage + 仅对尾部估算（CJK-aware，图片固定成本）；估算系数可校准（Vibe `correction factor`）；未知上下文窗口要显式报错而不是静默不压缩。
6. **工具输出是视图**：单结果上限 → spill 到 artifact/句柄 → turn 上限 → 剪旧输出 → 摘要；句柄可 `read_tool_result(range|query|search)`（fx）；头尾比例 40/60 或 1/3+2/3；截断提示带路径 + grep/sed 建议；规则文件（skills）保护不 spill。
7. **编辑格式是插件，且要可验证**：精确唯一匹配 + `replace_all` + 模糊/缩进回退仅唯一时；**hashline 锚点编辑**（grok-build）；lint 门控只拒新错误（SWE-agent）；read-before-edit/stale 写保护（forgecode、Hermes、MiniMax）；多文件原子；拒绝截断写（Codebuff）；可选 tree-sitter 校验 + 整文件重写回退（Plandex）。
8. **工具调用修复与循环防护**：规范化/配对/关闭截断 JSON（Reasonix）；把纯文本伪调用提升为结构化调用（OpenClaw `tool-call-repair`）；3 次重复提示→20 次停、A-B-A-B、no-progress=40 步无文件改动停、重复输出检测、失败预算注入 `attempts_left`（forgecode）。
9. **权限与沙箱分层**：确定性 allow/deny/ask 规则（last-match-wins 或 deny>ask>allow）+ shell 子命令分解 + 敏感路径保护 + 记住的授权；审批与隔离分离；子代理默认拒绝/继承缩小；taint 模型（网络结果剥离 owner 权限）；OS 沙箱在 spawn 处强制（Seatbelt/Landlock/bwrap/Windows 受限令牌/Job Object）。
10. **服务/扩展保持数据驱动**：skills 用 `SKILL.md` 目录渐进披露；hooks 少而类型化（pre/post tool、stop 可否决完成并注入反馈）；MCP 工具延迟加载（`tool_search`）+ 命名空间；子代理角色化 `explore/worker/verifier` 且文件写互斥。
11. **Shell 会话语义**：默认 120–300 s；超时/等待阈值自动转后台而非杀；后台任务 ID/游标输出/wait/notify/stop；TERM→KILL 进程组；持久 cwd/env；可插拔执行后端。
12. **可审计、可复跑**：确定性 mock provider + 脚本化 parity/scenario 测试是标配（claw-code、oppi、dsh 快照测试）。

### 7.5 Tea 设计增量

原 §5 结构保留，增量如下：

```
tea/crates/ 追加
  tea-kernel/     # 纯 reducer：Input{id,Command} → Action；lease/seq；防乱序/重复（Vibe/MiniMax 模式）
  tea-edit/       # 编辑格式插件：search_replace / apply_patch / hashline / udiff；lint 门控；原子批
  tea-repair/     # 工具调用规范化/配对修复/截断 JSON 关闭/伪调用提升
  tea-repomap/    # 可选：tree-sitter def/ref + PageRank + token 预算（Aider 思路，feature-gated）
  tea-checkpoint/ # pre-edit 快照（Previewer 注入点）+ rewind(code|conv|both)；不进 git
  tea-sandbox/    # 执行后端：local / Windows Job Object / 受限令牌 / Landlock / Seatbelt
```

- **M0 加**：事件日志先于一切（append-only JSONL + `seq/parent_id`）；turn 事务与取消令牌；工具元数据 `read_only/parallel_safe/interruptible`；只读工具并行、写工具串行；`te run --json` 输出同一事件流。
- **M1 加**：提示三段+缓存断点；`usage` 锚定 token 计数；8 段结构化 checkpoint；`shared_prefix` 压缩请求；`View` 配对不变量；`tool_result` spill 句柄（`read_tool_result` 在 M3）。
- **M2 加**：权限流水线（规则→session 授权→只读自动放行→模式）；审批弹窗；shell 子命令分解；`/undo` 走 checkpoint 非 git。
- **M3 加**：`explore/worker/verifier` 三类子代理 + 写互斥；`SKILL.md` 目录懒加载；hooks（PreToolUse/PostToolUse/Stop 可否决+注入）；MCP `tool_search` 延迟加载；hashline/apply_patch 编辑；repomap 可选。
- **M4 加**：OS 沙箱后端（优先 Windows Job Object + 受限令牌，再 Linux bwrap/Landlock、macOS Seatbelt）；循环/无进展/重复输出检测；失败预算；确定性 mock provider + 场景/回放测试（含 bg 超时存活、输出句柄、进度条、edit 回滚、tool-call 修复）。
- **继续不做**：PTC/QuickJS 代码模式、多代理协调器账本、桌面/Electron/多通道网关、60+ provider、企业 RAG/多租户、WASM 插件沙箱。

### 7.6 全量克隆与清理状态（2026-12-25 更新）

- 44 个参考仓库均已补齐**完整工作树**；`qwen-code`、`kimi-code` 已删。第二批早期为稀疏检出的仓已全部重拉并校验：deepagents（5,437 commits）、openhands-sdk（3,421）、bionic-gpt（2,155）、zcode（13）、reasonix（13,306）、zoo-code（8,056）、oh-my-pi（51,632）、kilocode（35,263）、continue（21,569）、hermes-agent（95,309）；这 10 个仓与更早的 9 个全量仓已逐一执行 `rev-list --count HEAD` + `status --porcelain`（0 改动）校验后删除 `.git`/`.github`/`.gitignore`/`.gitattributes`/`.gitmodules`/`.git-blame-ignore-revs` 等无用 git 元数据；openclaw 审计后也已清理（详见下）。累计清理 **44 仓**，释放 **~7.4 GB**（本轮 11 仓：10 仓 6,040 MB + openclaw 221 MB；更早 33 仓约 1,187 MB）。
- **openclaw 例外说明**：其完整 git 历史在当前网络下不可行——官方 issue 记录 GitHub `size` ≈ 22.45 GiB、plain clone ~20.6–21 GiB pack（6,400+ heads / 766 tags / 14 万+ commits；主因是 `ui/src/i18n/.i18n/*.tm.jsonl` 被机器人高频重写导致 20 个 locale 文件产生 ~3.27 GB 增量 blob，见 openclaw issues #227371、#215120、community discussion #208870）。实际全量克隆跑到 7.6 GB 后放弃，改以 `git clone --depth 1 --single-branch --filter=blob:none` 取得 **HEAD 9deb3f787 的完整工作树（70,512 跟踪文件，clean；清理 git 元数据后 70,234 文件 / 896 MB）**，`src/agents`、`src/gateway`、`src/skills`、`src/memory`、`packages/agent-core` 等核心目录齐全；审计后已清理 `.git` 等元数据。代价：只有 1 个 commit，无历史/blame；如需历史可后续按需 `--filter=blob:none` 补取（~594 MB，69 s 级）。
- 早期稀疏检出的结论已由 §21.1–§21.5 修正（如 hermes-agent 实际含 `hermes_cli/` 1,083 py、全仓 14,641 py/3.56M 行；zcode 真 loop 在 `apps/zcode-cli`）；阅读时以 §21 为准。`claude-code/` 仍只是上游公开仓的文档/插件/树元数据（本体闭源）。
- 未做的事：未编译任何参考仓库；未跑其测试；榜单数字来自公开页面快照（HF Space / benchmarkalmanac / LM Studio 博客 / arXiv），未独立复测。

---

## 8. 缓存命中工程（Prompt Cache Engineering，2026-12-25 补）

> 目标：**不牺牲回答效果、不裁剪必要上下文**的前提下最大化前缀缓存命中，降低 token 成本与延迟。缺陷部分见 §4，不再在此重复。

### 8.1 各 provider 缓存机制（实现前以官方文档为准）

| Provider | 机制 | 关键约束 | 用量字段 |
|---|---|---|---|
| Anthropic Messages | 显式 `cache_control` 断点（最多 4 个），TTL 默认 5 min（可 1 h） | 前缀必须逐字节一致；最小可缓存长度随模型（约 1024–2048 token，需核实）；断点前的 system+tools+messages 才计入 | `cache_creation_input_tokens` / `cache_read_input_tokens` |
| OpenAI | 自动 prompt caching（前缀 ≥1024 token 自动生效） | 前缀稳定即命中；按 128 token 块粒度 | `prompt_tokens_details.cached_tokens` |
| DeepSeek | 自动 context/prefix cache（按块命中，支持部分命中） | 前缀越长收益越大；按账号/模型分域；无显式断点 | `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` |
| Google Gemini | 隐式缓存 + 显式 `cachedContent`（TTL） | 显式缓存对象有独立生命周期与计费 | `cachedContentTokenCount` |

### 8.2 提示前缀 ABI（硬规则）

1. **会话内冻结前缀**：L0 系统核心指令 + 工具定义、L1 项目指令（AGENTS.md/CLAUDE.md）+ skills 目录 + memory 快照，整个会话**逐字节不变**。工具按名排序、schema 字段序固定、JSON canonical 序列化。
2. **分层布局**：
   - L0 固定：身份/规则/工具 schema
   - L1 半稳定：项目指令、skills 目录、memory 快照（会话开始冻结）
   - L2 易变：当前日期时间、cwd、git 状态、环境、`[STATE]`、用户输入、tool results、提醒（reminder）——只出现在最新消息尾部，绝不回写 L0/L1
   - L3 压缩 checkpoint：追加在尾部；之后继续只追加
3. **只追加历史**：禁止编辑/重排/删除已发送消息；steering/follow-up 作为新消息追加；压缩 = 追加 checkpoint 事件 + 投影出新前缀（稳定前缀 + 摘要 + 最近原文）。
4. **断点放置（Anthropic）**：最多 4 个：① system 末尾 / tools 末尾；② L1 末尾；③ 最近一条 user/tool 消息；④ 可选滚动断点（放在最近大块 tool result 之后）。每次只移动「滚动断点」，前三个锚点不动。
5. **工具集稳定**：工具列表会话内不变；MCP/skill 用 `tool_search` 延迟加载，但 schema 一旦加入尽量固定到压缩边界再变；不要在轮次中间增删工具。
6. **模型/配置锁定**：同会话不切模型、凭证、endpoint、thinking effort、temperature、tool_choice；必须切换时视为新 cache 域并记录。
7. **推理块原样回放**：同模型+同凭证原样带回 thinking/signature/加密推理块；不改写、不重排；跨模型不带签名。
8. **工具输出确定化**：截断算法确定（同输入→同输出）；剥掉 `\r` 进度条、时间戳、随机 ID；同一结果用稳定模板渲染；不要把易变字段放进工具 schema 描述。
9. **压缩请求吃主缓存**：摘要/压缩请求复用主请求的 system + tools + projected history 作为前缀（`shared_prefix`），只在尾部追加控制消息。
10. **子代理/fork**：子代理继承同一稳定前缀；fork 保留父前缀（Deep Agents `mode="fork"`）；不同 cwd/模型/凭证另起 cache 域。
11. **TTL 与保活**：Anthropic 默认 5 min；长任务空闲接近 TTL 时可轻量续期或接受重建并记账；长作业用 1 h TTL。
12. **运行时信息走尾部（Context Epoch）**：date/cwd/git status/todo/plan/memory 更新、AGENTS 刷新一律作为尾部消息（Kilo context epoch / Hermes volatile 区 / Moltis、ZeroClaw 把日期放最后一条 user 消息）；L1 变化只在压缩/新 turn 边界重建。

### 8.3 缓存失效原因 → 对策

| 失效原因 | 对策 |
|---|---|
| 修改 system / tools 文本或顺序 | 会话冻结；变更走压缩边界或新会话 |
| 编辑/重排/删除历史消息 | append-only；投影生成，不改原事件 |
| 前部插入易变信息（时间戳、随机 ID、cwd、状态） | 全部移到尾部 L2 |
| 切模型/凭证/endpoint/thinking 配置 | 锁定会话配置；变更即新 cache 域并记账 |
| 工具输出/序列化不稳定 | 确定性截断 + canonical JSON + 版本号 |
| 压缩摘要放错位置 | checkpoint 追加到尾部；保留稳定前缀 |
| 前缀短于最小可缓存长度 | 保证 system+tools 达到阈值（~1–2k token） |
| 轮次间穿插 reminder 在头部 | reminder 也走尾部追加 |
| 同会话并发请求互相打断 | 单写者、同会话串行发送 |
| 临时改工具集（MCP 调用后增删 schema） | 延迟加载但 schema 固定；变更在边界 |

### 8.4 度量与验收

- 记录每次请求：`prefix_hash = sha256(canonical(system + tools + 到断点的 messages))`、`input_tokens`、`cache_read`、`cache_creation`（按 provider 映射）、`cache_hit_ratio = cache_read / (cache_read + cache_miss)`。
- 目标：长会话稳定阶段 `cache_read` 占比 **≥ 80%（争取 90%+）**；压缩后 1 个请求内重建前缀；单会话 `prefix_hash` 在压缩点之外必须恒定。
- CI 回归测试（M1 起）：
  - `cache_prefix_stability`：连续 3 次请求（中间插工具结果/用户消息），断言第 2、3 次 cached tokens > 0 且断点前 `prefix_hash` 相同。
  - `volatile_not_in_system`：system/tools 中不含日期、cwd、随机 ID。
  - `compaction_reuses_prefix`：压缩请求的 system+tools+history 前缀与主请求一致。
  - `prefix_changed_on_tools`：中途改工具 schema 必须测试失败（提示走边界）。
- 成本 A/B：同任务对比「有/无缓存规范」的总 token 与费用；`cache_hit_ratio` 写入 session usage 事件。

### 8.5 边界（不为缓存牺牲效果）

- 易变信息**仍要进**上下文，只是放尾部；不能为了缓存省略任务所需事实。
- 缓存不能替代压缩：接近窗口仍须 checkpoint 压缩；压缩点就是前缀重建时机。
- 跨会话/跨 provider 不保证命中；迁移时重新预热并记账。
- 权限/安全判断不依赖缓存。

### 8.6 实际观察到的缓存破坏源（Claude Code 运行时，2026-12-25）

| 观察到的现象 | 为什么会破坏缓存 | Tea 对策 |
|---|---|---|
| 会话中途 MCP server 断开/重连（本轮 `duckdb`、`context7` 断线提示）导致工具清单变化 | 工具 schema 在前缀中，增减任一工具 → 整个前缀失效 | 工具目录快照化：会话内固定；MCP 用 `tool_search` 延迟加载且 schema 冻结；变更只在压缩/新 turn 边界批量应用 |
| 技能列表（"The following skills are available…"）随可用技能变化 | 技能目录处于 system 提示中；增删任一行破前缀 | 技能目录排序固定、会话内冻结；新增走尾部提醒/下一次会话；目录只留 name+description 紧凑格式 |
| 自动记忆（`MEMORY.md`）在会话中被注入/替换 | 若插入 system 或历史前部即破前缀 | memory 快照放 L1 会话冻结；更新在压缩/新 turn 边界或作为尾部提醒 |
| IDE 打开文件/选区、环境日期、system-reminder 插入 | 易变状态；进 system 前缀就每次失效 | 一律走尾部 L2；system 不写日期、cwd、打开文件、状态 |
| 长会话里 date 跨天变化 | system 里的日期字段每天失效一次 | 日期只放最后一条 user 消息（Hermes/Moltis/ZeroClaw 同款） |
| 会话中切模型/端点 | 缓存域按模型/凭证隔离，切换即 0 命中 | 锁定会话模型配置；切换显式记为新 cache 域并重新预热 |
| 大段工具输出（`git status`、目录扫描）进消息 | 尾部追加不破前缀，但增加未缓存输入 token | 统一截断/落盘句柄；大输出不进消息体，只给摘要+句柄；重复查询走幂等缓存 |

> 一句话：**前缀里只放「整个会话不会变的东西」，其余全走尾部或压缩边界。**

### 8.7 Tea 落地增量（接 §5/§7.5）

- `tea-context`：`PrefixLayout{L0,L1,L2,L3}`、`canonical_json()`、`prefix_hash()`、`CacheBreakpoint`、`volatile_tail()`、`cache_usage`、`compaction_shared_prefix()`。
- `tea-llm`：Anthropic `cache_control` 注入（4 断点，TTL 可配）；OpenAI/DeepSeek/Gemini 保持前缀稳定 + 解析各自 usage 字段；禁止轮次内切换模型/配置（切换即新 cache 域）。
- `tea-session`：每请求记录 `prefix_hash`、cached token、命中率；压缩事件记录 checkpoint 前缀。
- `tea-core`：`attempt_ledger`、完成门禁（验证器 verdict）、结构化工具结果（exit_code/stderr/首行错误、pipefail）。
- M1 出口判据追加：`cache_prefix_stability`、`volatile_not_in_system`、`compaction_reuses_prefix` 全过；长会话稳态 `cache_read ≥ 80%`。

---

## 9. 44 个 harness 代码审计表：优点 / 缺点 / 可弥补我的缺陷 / 多余的优点

> 基于只读代码审计（§2、§7.3）；「可弥补」列用 §4 的 D 编号回指；「多余」= 它确实强但 Tea 不需要/不建议抄的部分。

| Harness | 优点 | 缺点 | 可弥补我的缺陷 | 多余的优点（不抄） |
|---|---|---|---|---|
| **pi** | 极简循环 + steering/follow-up 队列；JSONL 树形会话/fork；分段 system prompt 逐段 diff；skills 懒加载；差分渲染 TUI；~40 扩展事件 | 无内置权限/沙箱；bash 管道输出、超时杀整组（后台服务陪葬）、无默认超时；交互文件 7.5k 行单体；默认提示含 Pi 文档块 | D1（树会话/分段）、D6（扩展钩子 gate）、D12（截断落盘）、D13（steering） | 自研差分 TUI、Chord/durable/telemetry/evals 包、Slack 集成 |
| **oppi** | evidence-driven 12 修正：bash 落文件、300s 超时且不杀后台、1/3+2/3 截断、去 `\r`、edit 回 diff、参数别名、820 token 提示、只列真实工具；场景测试套件 | 常量按榜单沙箱调死；Linux `/proc` 依赖；单文件扩展 433 行硬改 Pi | D2（diff 可验证）、D5（别名/完整报错）、D6（提示明确）、D9（精简提示）、D12（截断） | Harbor/HLB 榜单集成与补丁 |
| **opencode** | durable inbox→turn→step；工具随流并发+部分结果持久化；权限通配 last-match-wins；结构化压缩+提前 60k 预算+0.85/0.7/0.5/0.35 缩减阶梯；SQLite 会话/分支/子代理 | 无 LSP 运行时；SSE 有损需 resync；V2 重写 Effect/HttpApi 服务化复杂；多客户端体系重 | D1（checkpoint 投影）、D3（恢复结果分类/重试）、D5（叶级权限）、D12（落盘）、D13（流式并发） | TS server+SolidJS TUI+Rust `cli-rs`+桌面端+多语言 README+Zen/Go 商业层 |
| **dsh** | 全插件 Cordis；durable-first SessionEvent（模型可见=已入日志）；system 分段只追加变更保缓存；压缩逐字节重放 system+tools；审批预设+OS 沙箱（bwrap/Landlock/Seatbelt/Windows 受限令牌）；分层 profile/patch | 无内置步数上限；插件失败关 turn；apply_patch 可部分提交；patch 整配置替换；pre-stable API 复杂 | D1（日志即事实+投影）、D6（审批 gate）、D7（沙箱/隔离）、D12（spill）、D13（子代理/teams） | 一切皆插件（Cordis 学习成本）、Web/Electron 桌面、Typert RPC、PTC/Code Mode、Python SDK |
| **codex** | ~100 crate 边界清晰；`ToolExecutor` trait+exposure 分级+并行标记；app-server JSON-RPC；OS 沙箱最全（Seatbelt/bwrap/seccomp/Windows ACL/受限令牌+网络代理）；apply_patch；rollout JSONL+SQLite；tool_search；hooks | crate 图巨大；单 vendor 默认；沙箱平台成本高；编译/维护重 | D5（沙箱/审批/execpolicy）、D1（rollout/thread-store）、D10（确定性 patch）、D12（截断器） | 100 crate 工程/Bazel、V8 Code Mode、cloud/voice/realtime/多登录方式 |
| **crush**（Go，FSL） | 存储保全文、请求视图先 prune 旧大工具输出；压缩保尾+recent user turns；内嵌 shell 解释器+coreutils；权限模式 normal/yolo/sysadmin；hooks 退出码阻断；SQLite+checkpoint | FSL 非竞争许可不可抄代码；无 OS 沙箱；Go 单模块 | D1（prune 旧输出+checkpoint）、D5（权限分级）、D12（输出分页） | Bubble Tea TUI/主题、多行内 shell 兼容层 |
| **goose**（Rust） | Operation 状态机（行为=持久化对话的函数，非内存状态）；oi-kit 独立 lib（agent/context-management/providers）；声明式 provider JSON；MCP 原生；recipes/skills/hooks | 无 OS 沙箱；workspace 656M（本地推理/多前端拖累）；MCP 化一切启动成本 | D1（effect 状态/持久化）、D3（状态机边界清晰）、D8（recipes/skills） | 本地推理 candle/llama-cpp、Electron 桌面、聊天通道、uniffi 绑定、iroh P2P |
| **gemini-cli**（TS） | PolicyEngine 集中审批+多模式；~12 生命周期 hooks；压缩 50% 阈值+30% 保留+50k 工具响应预算+防摘要膨胀；continue nudge；三平台 sandbox manager；extensions/skills/A2A | 单 vendor；TS 重包/策略层多；已转向闭源 Antigravity | D6（PolicyEngine）、D2（防膨胀摘要）、D12（输出预算）、D7（确认流） | Ink TUI、VS Code companion、A2A server、Google auth/Vertex、extensions registry |
| **aider**（Python） | 非工具编辑流；repo map（tree-sitter def/ref→PageRank→token 二分）；14 edit formats 按模型选；失败反射+最近行提示；auto-commit/undo；lint/test 反馈 | 无工具调用/长程自主；无沙箱；全文件重发贵；2026 起停滞；fuzzy 分支死码；dry-run 不校验 | D10（确定性编辑/匹配诊断）、D11（仓库索引/预算）、D2（有界反射重试）、D12（文件预算） | 语音/图片/URL、watch-files、web UI、14 格式全抄（只留 3 种） |
| **reasonix**（上游 2.x Go，已归档） | cache-first 不变量（阈值以下不改历史）；planner/executor 双会话；工具调用修复（closeTruncatedJSON/配对/Name 回填）；Previewer per-turn checkpoint rewind；deny>ask>allow>fallback；MCP 插件；ACP | 上游 2026-11-12 归档；2.x 膨胀（delegation/goals/worktrees/SSH/hooks）；Windows 沙箱关闭；checkpoint 不覆盖 shell 外部修改 | D1（缓存不变量+checkpoint）、D5（工具修复/权限）、D6（审批/配置）、D13（双会话隔离） | Studio 桌面、Telegram/QQ/微信通道、extension protocol、goals/worktrees/remote SSH |
| **reasonix-legacy**（TS fork） | CacheFirstLoop + ImmutablePrefix；ContextManager；ToolCallRepair+StormBreaker；sandboxed FS；checkpoint+git rollback；纯 CLI（去 Web/桌面） | 停留 1.x TS 线 LTS；单人 fork；无新特性 | D1（ImmutablePrefix）、D5（调用修复）、D6（checkpoint） | 聊天通道、多协议 MCP/ACP |
| **reasonix-fork-hamza / taurusduan**（Go forks） | 保留上游全部并出 Windows 预编译 `fork-v*`；taurusduan 为 1.x 快照便于对照 | Hamza 改动尚小（早期个人延续）；taurusduan 冻结快照；无独立创新 | 仅作参考对照（无可直接补 D 的新机制） | 同上游 |
| **minimax-code**（TS） | turn lease+commit 事务（sessionId/turnId/leaseId/seq/AbortSignal）；PTC QuickJS 严格配额；8 段 checkpoint；shared_prefix 压缩复用主请求前缀；输出预算 max(0.8reserve, window/8)；explore/worker/verifier；SQLite ledger；artifact spill；权限检查器+shell AST+trash 重写 rm | 厂商 57% token 声明不可审计（arXiv 2612.13801 文档未随仓）；kernel ceremony 重；auto 模式云端分类器（数据出境）；部分关键包不在公开仓 | D1（8 段 checkpoint）、D2（verifier/事务提交）、D3（循环守卫/重试）、D12（spill/artifact）、D14（verifier） | PTC/QuickJS、Bunny 协调器、TS/Python SDK、ACP、多协议 BYOK、桌面/云分类器 |
| **hermes-agent**（Python） | 三区 prompt（stable/context/volatile）+4 cache 断点/TTL 时钟/生命周期经济学；usage 锚定 token；MEMORY/USER 限额冻结；spill 100k/结果·200k/turn·MCP 50k + 40/60 头尾；read-before-write 版本指纹 ledger；工具 guardrails+stop gates+turn retry；SKILL.md 懒加载+background review；SQLite FTS5 session_search；DeepSeek 显式 thinking/reasoning_effort（全量审计 §21.5） | 14,641 py/3.56M 行（tests 10,413/2.16M）；43 个 `turn_*.py`、40+ retry 守卫难审计；provider folklore 硬编码；本地无 OS 沙箱；默认无限轮数 | D1（usage 锚定/压缩）、D8（记忆/技能/搜索）、D3（budget/guards/retry）、D6（审批/stop gates）、D12（spill 预算）、D13（分段并行） | 16+ 聊天通道、语音/浏览器/kanban/cron、多 provider OAuth、plugin catalog |
| **openclaw**（TS） | host 无关 agent-core 库；工具可在响应流式期间执行+steer 队列；CACHE_BOUNDARY/工具冻结/cachePrewarm/前缀稳定性测试；context-engine 插件契约；压缩 9 段 checkpoint/reserve 16,384/keep 20,000/0.85 阈值/溢出压一次；session entry 树+Supersedes；taint+外部内容信封+分层审批+Docker 沙箱；failover 重试阶梯/重复与退化检测（全量审计 §21.5） | 70,512 文件/16.98M 行（非测试 TS 6.49M+测试 7.25M，25,467 测试文件）；`src/agents` 5,932 文件、多 runtime/shim/多套压缩难审计；默认 exec=full、sandbox=off、子代理无超时；**无 read-before-edit 账本**；taint 对 owner turn 不撤权；provider folklore 多 | D1（context engine/树会话/checkpoint）、D5（taint/审批/沙箱/工具修复）、D7（外部内容信封/taint）、D13（流式工具调度/steer/interrupt）、D6（缓存边界/策略）、D12（16/32/64k+70/30 截断落盘）、D3（failover/重复守卫） | 多通道网关、companion apps/device nodes、语音/媒体、cron、多代理管理、Codex 第二 runtime、Code Mode、cloud workers、QA lab |
| **deepagents**（LangGraph） | middleware 栈（Filesystem→SubAgent→summarization→tool-call repair→skills→cache→memory→HITL）；子代理隔离 + fork 保前缀；摘要 0.85/0.10；>20k 结果 spill `/large_tool_results/{call_id}` + 历史写 `/conversation_history`；FilesystemPermission（allow/deny/interrupt）；dcode CLI+SQLite+沙箱 provider | 绑 LangGraph/LangChain；dcode 依赖本地 `langgraph dev` server+HTTP/SSE 重；shell 可绕过路径规则；plan 工具非默认 | D1（摘要+history 文件）、D2（HITL）、D6（权限规则）、D12（spill）、D13（子代理隔离/fork） | LangGraph 平台部署/LangSmith tracing、多 sandbox provider、JS 版本 |
| **openhands-sdk**（+ openhands UI 仓） | EventLog 不可变事件树（id/parent_id/fork/walk_back）；View 不变量（tool_loop/batch atomicity、tool_call_matching、observation_uniqueness）；Condenser 管线；Workspace 抽象（local/remote/Docker/Apptainer/cloud）；ConversationState 状态机+500 上限+成本预算+stuck；Stop hook 可否决 FINISHED；AgentServer REST/WS；6 类 hooks | 210KB local_conversation、167KB llm.py 难啃；Pydantic 层层嵌套；LiteLLM 耦合；UI 仓与 SDK 分离易混 | D1（事件树/View/condensation 事件）、D2（stop hook/预算）、D6（确认流）、D7（Workspace 隔离）、D13（remote execution） | Agent Canvas Electron UI、云端沙箱、多 workspace 后端、A2A |
| **antigravity-sdk-python** | Python SDK + 闭源 Go localharness 的进程边界；stdio 4 字节 protobuf 握手 + localhost WS protojson；init 快照（history/usage/sandbox status）；host 回调工具/hooks/policies；LiteRT 压缩上限 `max(1024, kv−out−8192)`；平台 wheel 打包 | 核心闭源不可审计/不能本地跑；alpha；双进程故障面；protojson 桥接复杂 | D3（隔离边界/状态机）、D5（进程隔离）、D6（回调审批）、D7（policy fail-closed）、D13（可嵌入协议） | LiteRT 端侧、Vertex/Gemini 配置、各平台 wheel 构建 |
| **claude-code 仓库 + claw-code** | 官方仓提供插件目录规范/hooks JSON/策略模板/MDM 示例；claw-code：同步 trait `ConversationRuntime<C,T>`、每条 tool_use 必有 tool_result、显式权限阶梯 `privilege_rank/covers`、hooks 三事件、JSONL 原子写、mock Anthropic + parity 测试、小 claw-analog | Claude Code 闭源无源码；claw-code 自述 museum exhibit 非生产、巨无霸单文件（831KB/475KB）、parity 声明过时 | D2（mock/parity 验证）、D6（权限阶梯）、D5（工具结果完整性）、D14（确定性测试） | 复刻全部 slash commands/插件市场/telemetry/SDK 兼容面 |
| **bionic-gpt**（Rust，同名不同物） | Rust 分层 crates（agent-harness/tool-runtime/sandbox/builtin-skills/rag/gateway/db）；sandbox 与 tool-runtime 边界；builtin-skills；企业向审计/SSO | 面向企业平台非终端编码；重（k8s/docker/RAG）；与 LM Studio Bionic（闭源）无关；star 少 | D7（sandbox/tool-runtime 隔离）、D8（skills 沉淀） | RAG/SSO/k8s/多租户/网关/数据集控制台 |
| **zcode**（TS，稀疏） | `architecture-policy.yaml` 机器可读依赖规则+依赖图；host/lease/transport 拆分；session-control 共享域（app 与 CLI 复用）；CommandInbox 序列化输入；workspaceIdentity 与 path 分离；provider 兼容层/tool-search/live config/skill catalog | 本机仅根文档/契约，实现不可验证；Electron/多端表面巨大 | D5（租约/身份分离）、D6（机器可读架构约束）、D13（CommandInbox 串行化） | Electron 桌面、移动远程控制、web share、design-runtime、formal-proof |
| **grok-build**（Rust） | typed Tool+对象安全 ToolDispatch+tool packs；bash `block_until_ms`≈30s 自动转后台不杀；hashline 锚点编辑+codex apply_patch 模糊 hunk；压缩 85%+提前 10% 后台 pass-1（指纹校验）；sandbox profiles+权限管线+hooks；append-only session+rewind_points+FTS5；MCP 经 search_tool/use_tool 懒加载 | 快照 2026-09-29 停更导出；生成式 root Cargo.toml；外部贡献关闭；~100 crate 耦合重；macOS 网络阻断 no-op、内置 profile fail open | D2（hashline 防过期编辑）、D6（权限管线/沙箱 profile）、D1（rewind/append-only）、D12（输出上限/后台）、D5（延迟工具） | 100 crate 工程、ratatui 全套 TUI、plugin marketplace、leader/ACP 多端、voice-host |
| **fx**（Zig） | 纯 recovery 状态机（1/2/4/8/16/30s+jitter+Retry-After）；tool-result 64KiB 内联、超限 spill 句柄 8MiB + `read_tool_result(range\|query\|search)`；toolbox 元工具按需加载 skills/MCP schema；压缩 80%+保留 4 最新 turns/user 原文；权限 gate+reviewer（fail-closed）；log.jsonl+blobs；libfx 幂等 messageId/跨进程恢复；零依赖单二进制 | 实验性；无 OS 沙箱；Zig 工具链/生态；reviewer 成本延迟；local store 100ms 轮询；架构迁移未完 | D12（spill 句柄/按需读）、D3（确定性状态机）、D6（权限 gate fail-closed）、D5（单二进制/可嵌入）、D1（压缩保真） | WASM/NAPI 嵌入、Vercel sandbox、animation/TUI 细节 |
| **oh-my-pi**（TS） | provider-native compaction；relevance-ordered「shake」（dead-weight elision→structural→full elision）；tool-result pruning 受 prompt-cache lookback 约束；branch summarization；mnemopi SQLite 记忆（banks/embeddings/episodic/triples/矛盾跟踪/consolidation）；provider-anchored token accounting；60+ providers；reactive TUI | 本机缺大半 coding-agent；体量大/安全面大（eval/browser/desktop）；provider 特例多；榜单声明不可审计 | D1（cache-aware compaction/branch summary）、D8（mnemopi 记忆）、D3（token 锚定/缓存稳定）、D12（pruning/elision） | 60+ providers、桌面/浏览器控制、eval/自适应实验、native/Bun 优化 |
| **cline**（TS） | per-tool retry 策略；48k 字符/2k 行/2k 每行输出上限+头尾省略+恢复指导；plan/act 预设=硬工具边界；git stash checkpoint+事务还原；原子 JSON/JSONL session+manifest+fork；command-guard；MCP allowlist/OAuth；subagents/teams；hooks | 面大/代码多；命令黑名单非沙箱（文档自承可绕过）；plan 仍保留 shell；多宿主扩展维护重 | D6（plan 硬边界/command-guard）、D12（截断提示）、D3（per-tool retry）、D1（checkpoint/原子会话）、D7（工具策略/hooks） | VS Code/JetBrains/Zed/Cursor 多宿主、browser_action、teams UI |
| **codebuff**（TS） | 80% 压缩+idle/cache-aware summaries；tool results cap `min(64k, budget/4)`；no-progress 停（40 步无文件变化）；fuzzy replace 唯一性守卫+closest-line hints；truncated-write guard；sandboxed shell broker；MCP 名 sanitize/hash；trust gates | `handleSteps` 是 eval 无隔离；schema/prompt 复杂；云账号/credits 绑定 | D2（fuzzy 唯一性/写入守卫）、D3（no-progress/cache 压缩）、D12（budget 守卫）、D1（cache-aware compaction）、D7（trust gates） | 云端 credits/计费、agent 模板市场、handleSteps eval |
| **plandex**（Go） | 分阶段状态机 plan→build→validate；tree-sitter 结构化编辑+语法检查+验证阶梯（失败换强模型）；累积 diff 沙箱+rollback；auto-debug 有界重试；规划 prompts | 无工具调用/交互搜索弱；prompt 语法刚性；修复调用贵；云服务收缩、仓库停滞 | D10（语法/结构化校验编辑）、D2（验证阶梯/失败修复）、D7（diff 沙箱/rollback） | 云服务/账号、多模型角色编排、旧 TUI |
| **trae-agent**（Python） | 简单 ReAct；`task_done` 完成工具 + `must_patch` patch 守卫；Docker executor 可换（local/docker）；JSONPath edit tool；clean trajectory schema；MCP stdio allowlist | 无上下文压缩/token 预算；bash 输出不截断；sentinel shell 脆；精确匹配编辑；无权限 gate；2026-02 停更 | D2（patch 守卫/显式完成）、D12（反面教材须补截断）、D5（sandbox 抽象） | JSONPath 编辑器、多 LLM 客户端 |
| **swe-agent**（Python） | ACI 经典：windowed viewer 100 行+持久光标+`state.json`；search 只回文件/匹配数并拒 >100 文件；lint 门控编辑（只拒新错误，展示前后窗口）；可组合 history processors；`.traj`+replay_config；hooks | 研究向/假设 POSIX 容器；flake8 特化；无 token-budget 压缩（溢出 autosubmit）；UX 弱 | D10（窗口/摘要/可验证编辑）、D12（旧窗口省略/search 摘要）、D2（lint 门控）、D1（history processors/省略标记） | SWE-ReX 部署、benchmark 评测栈、demo 重放 |
| **mini-swe-agent**（Python） | ~100 行循环可审计；异常即控制流（Submitted/LimitsExceeded/FormatError）；单 bash + 正则回退；10k 字符保头尾各 5k+收窄提示；ContextManager 即视图；90% 触发 9 段结构化压缩+replaced ids；多沙箱后端；cost/step/time 上限 | 无结构化文件编辑；无 resume；未知 window 时压缩静默关闭；格式错误可能重复计费 | D1（视图化上下文/压缩溯源）、D2（计费/格式错误控制流）、D12（截断提示）、D4（预算上限） | 多沙箱集成（Modal/SWE-ReX 等）、benchmark harness |
| **forgecode**（Rust） | 25 crate 分层；read-before-edit+原子多 patch；确定性结构化压缩（去重/每文件保最后操作/Handlebars 摘要，非 LLM）；tool failure budget+`attempts_left` 注入；doom-loop；restricted mode YAML allow/confirm/deny；SQLite 每步 upsert；hooks | 默认 allow-all 无进程隔离；结构化摘要丢对话细节；UI 握手塞进 loop；trait 泛型约束重；0.1 版本 | D10（读前编辑/原子 patch）、D1（确定性压缩/失败预算）、D3（doom-loop）、D6（restricted mode）、D2（attempts_left 反馈） | UI 握手/样式、全 provider catalog |
| **openinterpreter**（Rust，Codex fork） | 继承 Codex 全部（tool exposure Direct/Deferred/CodeMode/hidden+ToolRouter、patch parser、OS sandbox、approval、JSONL+SQLite）；新增 chat-wire-compat（Chat Completions/Anthropic Messages 适配）与 Goal runtime（CAS revisions）；FORK_DELTA 钉上游差异 | 继承 100+ crate 复杂度与耦合；fork 维护成本高；README 的 `/harness` profiles 未落地 | D11（多协议 wire 兼容）、D5（sandbox/工具路由）、D1（projection context）、D6（approval/execpolicy） | V8 Code Mode、语音/云端/Goal 全家桶 |
| **nanobot**（Python） | `Tool` 带 `read_only/exclusive/concurrency_safe`；`context_governance` 测稳定前缀；SQLite checkpoints/pending inputs/history graphs；background exec session（yield_time_ms/poll/terminate）；bwrap/Seatbelt launcher；hooks 回调；memory MD+JSONL+GitStore；subagent/MCP/tool search | ~181k 行+159k 测试，「轻量」名不符实；16 通道/恢复面巨大难审计 | D13（并发元数据/exec session）、D1（前缀治理/checkpoint）、D6（workspace policy/sandbox）、D8（memory/journal） | 16+ 通道、WebUI、cron、语音/浏览器 |
| **zeroclaw**（Rust） | trait-only kernel ABI；独立 turn 引擎子模块（provider_call/stream_guard/parse/approval/exec/results/history/max_iter/steering）；loop detector 分级（Warning/Block/Break）；history pruner 保 tool 配对；HMAC tool receipts；4 处 cache 断点+日期不入 system；WASM 插件（fuel/内存/期限）；scoped memory；sandbox 后端；30+ channels | ~1.7M 行（含测试）crate/配置膨胀；维护面大 | D5（kernel 分层/取消/审批）、D3（loop detector）、D1（history pruner/缓存断点）、D7（WASM 沙箱/权限）、D8（memory） | 30+ 通道、网关 dashboard、语音、硬件/WASM 插件生态、多 memory 后端 |
| **moltis**（Rust） | 极小 `AgentTool` trait+`ToolAudience`(Trusted/Public) 作用域注册表；`LoopLimits` 简洁；KV-cache 安全布局（日期折入最后 user）；整串 shell 审批（仅安全独立二进制/管道，拒重定向/替换）；sandbox router/failover；hooks 串行修改/并行观察+circuit breaker；JSONL 会话+SQLite；hybrid memory FTS5+vector；SKILL.md；MCP | ~554k 行/59 crate 面广；sessions compaction 有遗留 `todo!()`；无插件市场 | D5（整串 shell 审批/sandbox）、D6（权限/熔断）、D1（缓存布局/压缩）、D12（50k 输出限制）、D8（memory/skills） | 语音 I/O、多渠道、Web UI、本地 GGUF、WASM tools、多容器后端 |
| **nullclaw**（Zig） | 678KB 单二进制；vtable Tool/Provider；一次 OpenAI-compatible 表驱动 50+ 厂商；每会话锁；comptime 特性门控；简截断/循环检测；多记忆后端；sandbox vtable（Firejail>Bubblewrap>Docker+Landlock）；prompt 按模型+上下文指纹 memoize；上下文文件 20k/24k 硬上限 | 手写内存/arena 易错；12k 行单体 agent；YOLO escape hatch；无 hooks/WASM 插件；生态小 | D12（20k/24k 硬上限/截断）、D5（沙箱 vtable）、D3（循环检测）、D6（autonomy/prompt 预算） | 26 通道、硬件/语音、MCP server、多向量后端、极简二进制极致优化 |
| **zoo-code**（TS，Roo fork） | 单工具一 turn 的确定性调度；双超时（agent 超时转后台、用户超时 kill）；shadow-git checkpoint 还原；模式=工具组（allowlist+file allowlist+模型）；auto-approval 分类+全子命令解析+保护配置；apply_diff/apply_patch/search_replace；截断输出落盘分页；condense+`truncationParent` 可回退 | Task.ts ~6.7k 行单体；单工具 turn 阻塞并行；fork 自已归档 Roo；生命周期 race 自承；仅 VS Code 生态 | D12（双超时/分页）、D6（模式权限/子命令解析）、D1（checkpoint/回退标记）、D5（保护配置） | webview/VS Code 宿主、模式 gallery、多 provider |
| **kilocode**（TS） | `CONTEXT.md` 上下文 epoch（typed sources/baseline，安全 turn 边界注入，保未改前缀）；cache 断点；压缩保 25%+旧输出剪枝（20k/40k）；last-match 权限+命令分解+external_directory+保护配置路径；hidden git snapshot 原子还原 transcript+files；SQLite/Drizzle；LSP 诊断；子代理 task_id 可续；doom loop 3 次停；重试 5 次 | Effect/Bun 复杂；多包（vscode/JetBrains/gateway/console）体量；商业分支；本机稀疏 | D1（context epoch/compact/剪枝）、D6（last-match/命令分解/保护）、D2（snapshot 原子还原可验证）、D5（LSP 诊断/命令解析）、D3（doom loop） | VS Code/JetBrains 扩展、gateway/console、codemode、telemetry 云 |
| **mistral-vibe**（Python+Rust） | Rust crate `mistralai-unified-harness` 纯 reducer（`HarnessInput{input_id,determinism,command}`→actions/observations，`action_id` 回报，拒 stale/乱序/重复）；阶段边界 checkpoint；`run_typescript`(Deno) 程序化并行/循环；`process.*` 游标式后台输出（waitMs≤30s）；结果 10k/25k token+文件；**token 估算系数校准**；typed 规则（tool ID+参数 glob allow/deny/ask+grant key）；hooks→rules→OS 沙箱（spawn 强制）；24 ADR | 本机稀疏缺 `vibe/` UI 与部分 host；双语言 host 逻辑重复；机械重；alpha | D5（reducer/action_id/OS 沙箱）、D6（typed 规则/审批）、D13（程序化并行/游标后台）、D10（估算校准）、D1（压缩） | Python host/Deno runtime、插件系统、多模型配置 |
| **continue**（TS，稀疏） | （据文档/设计，源码未拉全）YAML blocks/Hub 配置化；rules 文件可版本控制、可 CI 强制；AGENTS.md 自动发现；`create_rule_block` 让 agent 写规则；autocomplete/chat/edit/agent 四模式 | 本机仅根文件无法验证；收购/冻结传闻（API 仍活跃但方向不明）；agent 能力历史弱 | D6（规则版本化/CI 强制）、D8（规则沉淀） | 多 IDE 扩展、autocomplete/indexing 平台、Hub 市场 |
| **gptme**（Python，稀疏） | （据文档）极简 shell-first；工具插件化；本地模型友好；hooks/lessons；持久会话 | 本机稀疏无源码验证；体验/生态弱 | D11（本地/脚本化）、D8（lessons）、D6（hooks） | 多模型/本地适配、web UI/tauri |

---

## 10. 工具 / Skills / MCP 调用策略与门禁（Tea 设计，2026-12-25 补）

> 对应缺陷 D15–D18、D19、D24。核心立场：**「调不调工具」不能只靠提示词自律，必须由 harness 的 ToolPolicy 在 runner/executor 层强制**；模型侧只给短而稳定的决策规则（L0/L1 固定区，≤200 token）。

### 10.1 总原则：调用前问三问

1. **会改变决策吗？** 这个调用的结果（无论 X 或 Y）会改变我接下来的动作/结论吗？不会 → 不调。
2. **上下文已有吗？** 所需信息是否已在上下文且未过期（读账本 + mtime/hash 判定）？是 → 不重复调，直接用或只需校验。
3. **最便宜的足够工具是什么？** 成本/风险（token、延迟、权限、不可逆性）排序：本地只读 > 本地写 > 外部只读 > 外部写/不可逆；`grep` 先于读整文件，读范围先于读全文，单测先于全量测试。

### 10.2 必调 / 禁调清单

| 场景 | 必须调用？ | 工具 / 规则 |
|---|---|---|
| 项目当前事实（文件内容、目录结构、git 状态、命令输出、版本/配置） | **必调** | read / grep / glob / list / shell（只读） |
| 修改文件、改配置、运行有副作用的命令、网络写、发消息 | **必调 + 审批** | edit / write / apply_patch / shell；不可逆走审批 |
| 修改前的读 | **必调**（read-before-edit） | read（记录 hash/版本；过期编辑拒绝） |
| 修改后的验证 | **必调** | diff / test / build / lint / git status |
| 声明「完成 / 已修复 / 测试通过」 | **必调验证** | harness 运行 verify 命令，证据由 harness 记录；模型不得自评 PASS |
| API 签名、版本、文档、精确值（hash、计数、时间、token） | **必调** | 文档工具（Context7/官方文档）/ 计算工具（wc/sha256sum/tokenizer） |
| 用户明确要求搜索、抓取、运行、安装 | **必调** | 对应用工具（web_fetch / shell 等） |
| 纯通用知识解释、概念、语法、改写，且不涉项目事实 | **不调** | 直接答；涉及时效/精确值加一句不确定 |
| 同文件/同命令已读/已跑且未变化（读账本命中） | **不调** | 复用缓存结果，或只做失效校验 |
| 「以防万一」的探索、不会改变决策的调用 | **不调** | VoI 检查拦下 |
| 上下文已含答案且未过期 | **不调** | — |
| 与当前任务无关的探索/顺手重构 | **不调** | scope 清单拦截（D20） |
| 不可逆/破坏性操作且用户未要求 | **不做** | 需审批/先问（D24） |
| 同一失败签名的调用已失败 ≥2 次 | **停** | attempt_ledger 升层：换工具/换路/降级/报告（D3） |
| 相同 tool+args 在结果缓存中 | **不调** | 直接返回缓存并标注 cached |

### 10.3 一次工具决策的流程（harness 可执行的 check）

```text
on_tool_decision(step):
  if step.claims_done() and not verification.exists():   REQUIRE(verify)
  if step.is_edit() and not read_ledger.has_fresh(path): REQUIRE(read(path))
  if tool == read and read_ledger.fresh(path):           DENY_CACHED(result)
  if tool.is_irreversible() and not approval.granted():  ASK(approval) / DENY
  if result_cache.has(tool, args, state_hash):           RETURN_CACHED
  if attempt_ledger.sig_failures(tool, args) >= 2:       DENY -> ESCALATE
  if budget.exceeded() or calls_this_turn > cap:         FORCE_FINISH / DOWNGRADE
  if not policy.allowed(tool, phase):                    DENY(reason)
  return ALLOW
```

ToolPolicy 输出四种裁决：`ALLOW` / `ASK` / `DENY` / `REQUIRE`（要求先做另一个动作，如先 read 或先 verify）；模型只看到 `ALLOW` 后的调用或明确的 `REQUIRE/DENY` 原因。

### 10.4 阶段策略（Explore → Plan → Execute → Verify → Finish）

| 阶段 | 默认允许 | 禁止 / 限制 | 并行性 | 退出条件 |
|---|---|---|---|---|
| **Explore** | read / grep / glob / list / 只读 shell | 写、破坏性命令、扩权 | 只读可并行（受上限） | 事实足够形成计划；剩余不确定性清单 |
| **Plan** | 只读 + 文档 | 所有副作用 | 可并行 | Done 检查表（每项带验证方式） |
| **Execute** | edit / write / apply_patch / shell（审批） | 未读先改；越界文件（diff scope 审计） | 同路径串行；无关文件可并行 | 计划内改动完成 |
| **Verify** | test / build / lint / diff / status / 只读检查 | 新增功能；改测试断言（需审批） | 可并行独立检查 | 全过，或有结构化失败清单（不吞错） |
| **Finish** | 仅补证据用的只读调用 | 一切新副作用 | — | 输出固定三栏：证据 / 未验证 / 失败；无证据不得写「完成」 |

### 10.5 工具选择与结果处理

- **选最便宜的足够工具**；同类工具 canonical 名 + 别名表；未知参数报错必须列出全部参数（oppi 经验）。
- **结构化 ToolResult**：`{call_id, status: ok|error|timeout|denied|truncated, exit_code, stdout_handle, stderr_head, truncated, artifact_path}`。管道命令默认 `pipefail`，模型永远能看到真实退出码（D17）。
- **截断确定性**：头尾比例、去 `\r`、落盘句柄；同样输入→同样输出（缓存友好）。
- **空结果/超时/截断是独立状态**，不能折叠成「成功」。
- **不可重试标记**：非幂等写操作失败 → 不自动重试，需先探测状态（幂等键/确认）。
- **失败升级**：2 次同签名失败 → 升层（换工具/换路/降级/报告）；不换皮重试。
- **写后即回显 diff**（oppi）；批量编辑原子校验，失败全不落盘（或明确部分成功清单）。

### 10.6 Skills 调用策略（何时加载 / 何时不加载）

- **目录进 L1、正文不进前缀**：`<skill>{name, description, location}</skill>` 排序冻结在稳定区；正文仅通过 `skill` 工具加载为尾部工具结果（缓存友好）。
- **何时加载**：
  1. 任务领域/触发词与 `description` 匹配；
  2. 开始一个多步专业流程前（需要检查表/规范时）；
  3. 即将做高风险或易错操作前（权限、发布、加固、逆向、APK 等）；
  4. 项目约定类 skill 明确覆盖当前工作（如项目的构建/测试规范）。
- **何时不加载**：
  1. 简单问答/单行修改，已有上下文足够；
  2. 用户明确说不用；
  3. 多个重叠 skill → 只选**最具体**的一个（按 description 匹配分、作用域 project>user>bundled）；冲突则记录裁决；
  4. 加载后正文已在本会话 → 不重复加载（loaded 账本）。
- **加载后**：正文视为会话事实；压缩 checkpoint 保留「已加载 skill 名 + 关键约束清单」；不重复 `skill_view`。
- **安全**：第三方 skill 文本属于外部内容 → 扫描 + taint，不得覆盖 system 约束。
- **指标**：skill_load_precision（加载后是否真的用到）、重复加载数、漏加载率（该加载没加载）。

### 10.7 MCP 调用策略（何时用 / 何时不用 / 怎么不破缓存）

- **先问要不要 MCP**：内置工具能做的（读文件、grep、shell、web_fetch）优先用内置；MCP 用于内置覆盖不到的外部能力（浏览器、外部 API/DB、issue tracker、内部服务）。
- **schema 不直接灌进前缀**：用稳定代理工具 `mcp_call(server, tool, args)` 或两段式 `tool_search` + `use_tool`；顶层工具清单会话内冻结。MCP server 增减连接不删 schema，只标记 `unavailable`（防前缀缓存失效——D18/§8.6）。
- **命名空间**：`mcp__<server>__<tool>`；名字做 sanitize/长度限制；冲突时服务端前缀。
- **何时调用**：server 健康且已授权；任务需要其数据/动作；无本地等价；非重复（结果缓存）。
- **何时不调用**：未授权写操作；server 不健康/已熔断；同一失败签名 ≥2 次；能用内置完成。
- **健康管理**：每 server 超时/重试上限/熔断器/降级提示；断连状态进结构化结果，模型看到「不可用」而不是盲目重试。
- **安全**：MCP 结果按外部不可信内容处理（taint，剥离 owner 权限）；写操作走审批；server allowlist + OAuth 凭证隔离；schema 里不嵌入易变数据。
- **schema 预算**：直接暴露的 MCP 工具数设上限（如 ≤20，其余走 tool_search）；计入总工具 token 预算（目标 system+tools ≤ ~1.5k token 起步，工具多时提高但须有账）。

### 10.8 Harness 门禁不是提示词

- `tea-policy` 在 runner/executor 强制执行：read-before-edit、verify-before-finish、approval、budget、dedupe、read-ledger、attempt-ledger。模型绕不过（不能跳过 verify、不能自查 PASS、不能自改测试断言不经审批）。
- 所有门禁决定（ALLOW/ASK/DENY/REQUIRE）与理由写入事件日志，可审计、可回放。
- 指标（每次会话）：`tool_calls/task`、`redundant_call_ratio`、`tool_error_rate`、`verification_coverage`、`claim_without_evidence`（必须为 0）、`skill_load_precision`、`mcp_error_rate`、`cache_hit_ratio`。

---

## 11. 能力目标：harness 能把差距缩到多小（如实评估）

### 11.1 直接回答

- **harness 不能提升基座模型的原始推理与知识上限**——权重训练决定的东西，靠提示/工具编排改变不了。所以「单靠 harness 让本模型全面追平 Opus 5.6 / GPT-6.3 Astra」**不成立，我不会这样承诺**。
- **harness 能系统性消除「可避免的失败」**：工具误用、无验证、上下文丢失、重试失控、记忆缺失、权限/安全、输出噪声、停止条件差、范围蔓延。这些是"模型 × harness"里的 harness 乘数，在 agentic 任务上是真实且很大的（见下）。
- **可达的现实目标**：把「本模型 × Tea」的**配置表现**做到头部 harness 档位——即在 harness-sensitive 的评测上进入第一梯队；在纯推理/新知识/极难代码上仍有差距，只能用系统手段缓解。

### 11.2 依据（公开数据 + 本项目审计）

- HF Harness Leaderboard（固定模型只换 harness）：同模型不同 harness 差距可达 5–24 分；头部并列的 harness 与 Claude Code/Codex 同组；同一个 Oppi 仅 1 个 433 行扩展 + 12 条工具/提示修正就拿到 53.6% 第一（25 harness 口径）。
- SWE-bench Verified：同一模型跨 scaffold 34–63%；mini-swe-agent ~100 行循环 + 强模型 76.8%。
- Harness-Bench：106 题上 harness 极差 23.8 分，且无全局赢家 → 适配比"万能"重要。
- MiniMax Code 声称（arXiv 未审计）：token 省 57% → 成本/效率层 harness 效应真实存在。
- 我们的审计（§9）：oppi/fx/minimax/hermes/openclaw/dsh/swe-agent/mistral-vibe 等已有可直接搬用的机制。

### 11.3 差距 → harness 杠杆 → 预期效果 → 边界

| 差距 | harness 手段 | 预期 | 边界 |
|---|---|---|---|
| 上下文遗忘/证据丢失（D1/D12） | append-only+投影+checkpoint+检索+spill 句柄 | 高 | 受窗口预算与模型注意力上限 |
| 工具误用/不验证（D2/D15/D16/D17） | ToolPolicy 门禁+结构化结果+verify 门禁+缓存/账本 | 高 | 要求工具实现正确、门禁不可绕过 |
| 规划/分解/停止（D3/D4/D19） | Done 检查表+plan/execute 分离+子代理+budget/attempt_ledger | 中高 | 复杂任务的推理深度仍受模型限制 |
| 知识时效（D11） | 检索/文档工具/web_fetch | 中 | 取决于检索与来源质量 |
| 精确计算/度量（D10） | 代码/计算工具兜底 | 高 | — |
| 原始推理/新知识/极难代码 | 任务分解、多路径 sampling、verifier、模型路由（难子任务升级强模型） | 中低 | **这是系统组合，不是单模型能力；不能冒充模型本身提升** |
| 成本/延迟 | 缓存前缀 ABI+压缩+延迟加载+shared_prefix | 高（可用 50%+ 节省的行业证据） | 不能以牺牲效果为代价（§8.5） |
| 安全/权限/注入（D7/D24） | policy+审批+OS 沙箱+taint+最小权限 | 高 | 启发式审批非沙箱；必须真实隔离 |

### 11.4 验收方式（不靠自说自话）

- 用 harness 自身场景测试 + 记录回放（mock provider：前缀 hash 稳定、门禁触发、缓存命中、压缩保真）。
- 用公开基准以「模型+harness 配置」评估：Terminal-Bench 2.1/4.1、SWE-bench Verified（固定 scaffold 对比）、DeepSWE、Harness-Bench；同模型同 effort 对比不同 scaffold；遵守 HF leaderboard 规则（不读隐藏测试、失败如实计）。
- 报告固定三栏：证据 / 未验证 / 失败；同时报告 token 成本与 cache 命中率，不选择性报数。

### 11.5 路线（并入 §5 里程碑）

- M1：§10 ToolPolicy 基础（read-before-edit、verify-before-finish、结果缓存/读账本、结构化 ToolResult）+ §8 缓存测试；skills 目录懒加载。
- M2：审批/阶段策略/预算；Diff scope 审计（防 D20）；TUI 展示门禁理由。
- M3：MCP 稳定代理 + tool_search + 健康熔断；子代理隔离；attempt_ledger 升级；checkpoint/rewind。
- M4：OS 沙箱 + verifier 子代理 + 场景/回放评测套件 + 基准适配；按 §11.3 逐项验收。

---

## 12. 工程方法论：检索优先、难代码分解一次做对、模型分工与温度策略（2026-12-25 补）

> 用户指出的三点：① 能查到的先查、不重复造轮子；查不到的是创新性。② 难代码 = 小代码块 + 清晰逻辑 + 宁可多写慢写、一次做对、少返工。③ 参考 MiniMax Code：强模型校验、弱/低思考模式写代码、写码 temperature ≈ 0。本节把它们落成 Tea 机制，并修正 §11 的能力目标。

### 12.1 检索优先（不重复造轮子）

**先分清问题属于哪一类，再决定「查」还是「想」：**

| 类型 | 例子 | 处理 |
|---|---|---|
| A. 可检索的既有知识 | API 签名/版本、库行为、协议/规范、最佳实践、常见报错、算法与数据结构 | **先查**：官方文档/Context7、web 搜索、源码阅读、MCP 文档工具；查完再动手，不凭记忆 |
| B. 可复用的开源实现 | 上下文压缩、权限、沙箱、edit 格式、缓存前缀（我们 §9 已有 44 仓审计） | **先翻 §9/仓库**，直接借鉴或按许可移植（MIT/Apache 可用；FSL 只取思路） |
| C. 项目本地事实 | 文件内容、调用方、git 状态、配置、依赖版本 | 用 read/grep/glob/git 查（§10） |
| D. 查不到的 | 创新性设计、用户独特约束、未公开的上下文、取舍决策 | 这里才需要模型推理/创造（brainstorm、设计评审、实验验证） |

**Harness 机制（Know-before-build）：**
- 任务开始前先做「信息预算」：列出已知来源（文档/库/§9 表/仓库）→ 决定查什么；不允许在明显可查的问题上从零发明。
- 依赖优先：成熟 crate/库/工具能满足需求就直接用（先查维护度、许可证、安全、体积）；只有在（a）现有不合适（b）用户要求（c）调研后确认无解 时才自研，并把理由写进 ADR/事件日志。
- 查证结果缓存进本地 `evidence` 表（带来源/版本/时间），避免重复检索、供压缩后引用。
- **区分「查」与「抄」**：核对许可证（FSL 非竞争不可抄代码）、维护状态、安全公告；引用来源写进注释/文档。
- 新知识是可查的 → D11 的严重性下降；**创新性**（查不到）用多方案 brainstorm + 小实验 + 人审，这部分才是真正需要模型原创的地方。

### 12.2 难代码 = 小块 × 清晰逻辑 × 慢而准（一次做对）

**方法论原子（用户口径）：**
1. **代码是块组成的**：先定义块间契约（类型/输入输出/错误/不变量/边界条件），再写实现。
2. **先逻辑后代码**：先写步骤清单/伪代码/不变量说明，再动手；说清为什么、边界、失败模式。
3. **宁可多写、慢一点**：多写类型注解、断言、防御式检查、测试、文档/diff 说明；不省这些。
4. **一次做对 > 多次返工**：返工成本远高于首次多花的设计与检查时间；目标是一次写对，减少迭代轮次。

**Harness 机制：**
- **Blueprint（块计划）先行**：难代码任务先产出「蓝图」——模块依赖图、每块函数签名/类型、不变量、错误语义、示例/测试向量、验收清单；蓝图通过类型检查/评审（Planner 强模型）后才进入编码。避免「边写边改架构」。
- **分块单次生成**：每块带足上下文（类型定义、调用方、测试、约束）一次性生成完整实现（不是 stub→补全→再补）；块内一次到位，块间用编译/类型检查/单测连接校验。
- **「一次做对」门禁**：每块生成后必须过 `typecheck + unit tests + lint + 需求 checklist 逐条映射`；失败修的是该块（除非证明架构有误），不允许靠改测试/删断言通过（D20）。
- **慢而准**：难块允许更长 thinking / 更高 token 预算 / 升级强模型；先输出设计理由（design rationale）再写实现；自检清单允许，但禁止无意义的反复重写。
- **反模式拦截**：不先写行为错的 stub 再补；不每块重写整文件（增量 patch）；不在块间来回改接口（蓝图锁接口，变更走评审）；不靠「多跑几轮碰运气」替代设计。
- **多写 = 可验证**：默认要求每块附带类型、边界/错误检查、断言、单测、doc 注释、必要日志；这些既是质量也是验证证据。

### 12.3 MiniMax Code 式模型分工与温度策略

**角色（RoleRouter 配置化；同角色同模型/参数 → 各自独立缓存域）：**

| 角色 | 模型/思考强度 | temperature | 职责 | 约束 |
|---|---|---|---|---|
| **Planner / Architect** | 强模型，高 effort/thinking | 0.2–0.5 | 拆解、Blueprint、接口与不变量、验收清单；遇争议重新设计 | 不直接写大量实现 |
| **Coder** | 弱思考模式/更快模型（低 effort） | **≈ 0–0.2**（低温防跑偏），top_p 低 | 照蓝图逐块写实现与单测；不自由发挥/不扩 scope | 只改蓝图内文件；一次写完整块 |
| **Verifier / Reviewer** | 强模型，高 effort/thinking | 0–0.2 | 独立校验：编译/测试/需求逐条对照/边界/安全/性能；只读+可跑测试；有否决权 | 不复用 Coder 的自辩；只收需求+蓝图+产物+测试输出 |
| **Escalation** | 升级到强模型 | — | Coder 连续 2 次失败 / Verifier 否决 → 强模型重写该块或 Planner 重设蓝图 | 记录升级原因（attempt_ledger） |

**温度/采样细则：**
- 写代码：temperature 0–0.2（确定性优先，防偏移跑偏）；规划/创新：0.3–0.7；校验：0–0.2。
- 注意：部分 reasoning 模型 temperature 不生效或被固定；需实测并记录生效参数；参数属于缓存键，**同角色会话内固定**（§8）。
- **失败不靠升温/撞运气**：重试用更强模型、更多 thinking 或继续分解，而不是提高 temperature 发散；多路径采样只用于真正需要探索的环节（设计/命名），不用于实现。
- 成本平衡：弱/低思考写码省 token 与延迟；强模型只做规划与校验；Verifier 开销由减少返工抵消（与 MiniMax Code「强校验+弱写码+省 token」同思路）。

**Verifier 独立性（关键）：**
- 独立上下文/子代理：只给「需求 + 蓝图 + 产物 diff + 测试命令/结果」，不给 Coder 的推理与解释；
- 工具只读 + 运行测试/编译；不能修改源码/测试；
- 输出结构化 verdict：`PASS | FAIL + 证据(命令/输出/file:line) + 最小复现 + 违反的 checklist 项`；
- Verifier 也非万能：最终证据来自 harness 执行的编译/测试/检查（D2/D14）；Verifier 不通过不允许 finish（D19）。
- 防作弊：Coder 修改测试/断言/配置需审批；diff scope 审计（D20）。

### 12.4 对 §11 能力目标的修正

- **新知识/API/最佳实践可检索** → 不再是主要差距；主要差距收敛为：① 创新性（查不到，靠多方案/实验/人审）② 难代码的可靠性（用 §12.2 蓝图+分解+一次做对+验证门禁）③ 系统整合与成本。
- 因此「让配置达到头部模型+harness 效果」的路线更清晰：**先查/复用 → 蓝图分解 → 低思考低温写小块 → 强模型独立校验 → 门禁证据**；创新性问题用探索性流程（brainstorm/原型/人审），不混进实现阶段。
- 仍不承诺单模型全面超越前沿模型；承诺把可查的、可分解的、可验证的部分做到高可靠与低成本，并用基准与证据验收。

### 12.5 Tea 落地增量

- 新 crate：`tea-knowledge`（文档/搜索/依赖评估/evidence 缓存/许可证检查）、`tea-blueprint`（Blueprint/块计划/接口锁/ADR）、`tea-roles`（RoleRouter：planner/coder/verifier/escalation + temperature/effort 配置 + 各角色缓存域 + Verifier 独立上下文）。
- M1：§10 ToolPolicy 基础 + `tea-knowledge` 检索接口 + Blueprint 数据结构与验收清单。
- M2：Verifier 角色与独立子代理、verdict 门禁、diff scope 审计。
- M3：RoleRouter 全流程（planner/coder/verifier/escalation）、MCP/技能接入检索源、verifier 缓存。
- M4：基准验收（Terminal-Bench/SWE-bench Verified/DeepSWE）+ 成本/缓存/一次通过率指标（如 first-pass verify rate、rework rate、tokens/task）。

### 12.6 对这些建议的自我审查：合理处、可能的拖累、防 token 浪费护栏

> 用户问「这些建议是否拖累、是否多花 token」。结论：方向正确，但必须**按任务分级 + 预算闸门**执行；无条件全量套用可能让简单任务 token/延迟 ×2–4。

| 建议 | 合理处 | 可能的拖累 / 问题 | 护栏（Tea 做法） |
|---|---|---|---|
| **先查再动手** | 降幻觉、少造轮子、用成熟方案 | 查有延迟与 token 成本；可能查到过时/错误/大文档；可能变成拖延（一直查不决策）；重复查同一文档浪费 | 三问过滤：不确定性高吗？来源权威吗？查的成本 < 出错成本吗？；检索轮次/调用上限；evidence 缓存（文档/版本/时间，压缩后仍可引用）；稳定概念不查；官方文档优先、只摘相关段 |
| **拆小块 / 慢写 / 一次做对** | 显著提高可靠性、降低返工 | ① Blueprint+分块+多写+校验会让简单任务 **token/延迟 ×2–3**；② 把「一次做对」当教条 → 过度前置规划、分析瘫痪、拒绝必要迭代；③ 块太碎 → 接口协调开销；④ 「多写」若写成啰长注释/过度防御 → 纯增 token | **任务分级**：trivial 直接做；normal 块计划+typecheck/单测；hard/risky 才走完整 Blueprint+Verifier。把「一次做对」定义为**不盲目返工**，不禁止**工具反馈驱动的迭代**（编译/单测失败→定位→修，是低成本且必要的）；块界用确定性检查（编译/类型/单测/lint）做最快反馈；「多写」只写有验证价值的（类型/断言/边界/单测），不写散文；每任务时间/token 预算 + 停止条件 |
| **强模型校验 + 弱/低思考写码 + temp≈0** | 成本低、方差小、独立校验能抓错 | ① **弱 coder 上限**：难逻辑/新算法弱模型写不对，校验只发现不免费修复 → 反复打回+升级更贵；② 蓝图太大/太抽象，弱 coder 执行不了（跨模型指令损耗）；③ Verifier 用强模型读需求+diff+测试=**贵**，且它自己也会误判（假阴/假阳）；④ 三角色各付一遍输入上下文 → 输入 token 近似翻倍；⑤ temp 0 只降方差，不消幻觉；reasoning 模型常忽略 temperature；设计/规划用 0 会削创新；⑥ 切换模型 = 不同缓存域 | ① **分层启用**：简单任务强模型直接写或弱写+确定性校验即可（不需要 LLM Verifier）；难/高风险块才 planner→coder(low effort, temp 0–0.2)→编译/单测/lint→verifier(strong, 独立上下文)；② Verifier 前先跑**便宜确定性门禁**（多数错误在这里拦掉，省强模型 token）；③ 角色上下文按需裁剪：Planner 拿需求+约束；Coder 拿可执行蓝图+接口+示例；Verifier 只拿需求+蓝图+diff+测试结果；④ 升级阈值 + attempt_ledger；⑤ 用指标（tokens/task、first-pass verify rate、rework rate、verifier catch rate）决定是否保留三角色 |
| **缓存命中最大化** | 显著省 token/延迟 | 缓存写入也计费；TTL 过期要重建；为稳前缀堆无用样板/拉长上下文反而增成本 | 只放稳定且有用的内容；前缀最小够用（不过度堆料）；不为缓存牺牲新鲜度/效果；观测 `cache_read/(read+creation)` 与净成本 |
| **镜像站 / 代理池 / 删 .git** | 镜像降速、删 .git 省空间 | 实测镜像站不可用、代理池不可信/不稳（不采用）；删 .git 丢历史（已与用户确认的取舍）；这些不是会拖累 token 的点 | 保留现状（直连+分仓+重试）；清理只删无用元数据 |

**最可能拖累 token 的三处**：① 三角色各自重发上下文（输入 token 翻倍）；② 强 Verifier 反复评审/打回循环；③ 「一次做对」被当成「禁止迭代」导致过度前置规划。对应解法就是：**任务分级 + 确定性检查先行 + 角色上下文裁剪 + 预算/停止闸门**。建议先用基线数据测量（同任务「直接做」vs「完整流水线」的 tokens、耗时、一次通过率），再决定各级默认走哪条路径。

---

## 13. 上下文预算与「查阅资料 + 完成任务」并行时的上下文保障（2026-12-25 补）

> 核心原则一句话：**任务态常驻、资料按需进出、外部存储兜底、准入控制、证据优先压缩**。

### 13.1 三层账本：什么常驻、什么不常驻

| 层 | 存放位置 | 内容 | 是否常驻主上下文 |
|---|---|---|---|
| **Task State（任务态）** | 常驻 + 工作区文件（PLAN.md/DECISIONS.md） | 目标、用户约束、Done 检查表+状态、Plan/Blueprint、当前阶段、未决问题、最近失败、已加载 skill 约束 | ✅ 永远常驻、永不压缩丢 |
| **Evidence Ledger（证据账）** | `.tea/evidence.jsonl` + 上下文内卡片 | 结论、来源、版本/commit、定位（文件:行/URL）、原文摘录 ≤200–300 字符、可信度、许可、fetched_at | ✅ 常驻（卡片形态，不是原文） |
| **Artifact Store（产物库）** | `.tea/artifacts/<id>` | 工具全量输出、下载文档原文、生成脚本、子代理完整报告 | ❌ 不常驻；主上下文只留 handle + 摘要；按需 `read(handle, range|query|search)` 取 |

**铁律**：常驻区只放「任务态 + 证据卡 + 最近工具结果」，**不放资料原文**；资料原文进 Artifact Store，用 handle 引用。

### 13.2 Token 预算模型

- `W` = 模型上下文窗口；`F` = 固定开销（system + 工具 schema + AGENTS/skills 目录/memory 快照，目标 ≤1.5–3k）；`O` = 输出预留（min(模型最大输出, 8–16k)）；`M` = 误差/安全余量（≥5–10%）；可用 `C = W − F − O − M`。
- 默认分配（可配，按 provider usage 锚定校准）：
  - 任务态（Task State/Plan/证据卡）：≤ 25% C
  - 热区（最近对话与工具结果）：≤ 25% C
  - 冷区（资料/检索暂存，可随时落盘或丢弃）：≤ 25% C
  - 突发余量（读大文件/测试输出）：≥ 25% C
- 计量：provider 返回的 `prompt_tokens`/usage 为锚 + 尾部长度的字符估算（CJK-aware）；估算系数用「回报 vs 估算」校准（mistral-vibe 思路）。
- 阈值动作：
  - **60%** 提醒：停止预加载资料，只做 JIT 检索
  - **75%** 主动压缩（不等溢出）
  - **85%** 硬压缩
  - **95%** 紧急：只保留任务态 + 证据索引 + 最近 2 条消息；停止检索、先做任务或降级
- **永不丢**：目标/约束/Done 清单/Plan/证据索引/未决问题/最近错误原文/最近工具结果/已加载 skill 的关键约束。

### 13.3 「查阅资料」协议：JIT + 卡片化 + 子代理隔离

1. **查前先看账**：Evidence Ledger / 文档缓存已有 → 直接用卡片，不重复抓。
2. **一次只答一个子问题**：默认每子问题 ≤2–3 次查询；不对"顺便看看"的宽泛主题做无底洞检索。
3. **返回即卡片化**：检索结果先压缩成 `EvidenceCard`（结论 + 来源 + 版本/commit + 定位 + 摘录 ≤200–300 字符 + 可信度 + 许可 + fetched_at）；原文写 Artifact Store。注入主上下文的默认只有卡片（或最多 1 段 ≤2–4k 字符的相关摘录），放尾部 L2。
4. **大参考落成工作区速查文件**：长 API/规范/协议 → 写成 `.tea/notes/<topic>.md`（含目录/关键段/指向原文的 handle），需要时按 range 读；压缩或重启后从文件恢复，不靠记忆。
5. **子代理研究**：宽泛调研交研究子代理（独立上下文、独立预算、只读工具），只回传 ≤N token 的 memo + 卡片清单；原文留子代理产物/Artifact Store（openclaw/deepagents/swe-agent 思路）。
6. **冲突与时效**：卡片带 version/fetched_at；冲突就保留两张卡+标记，不合成模糊结论；过期（TTL）重查。
7. **安全**：资料是外部不可信内容 → 走尾部 + taint；**绝不写进 system/常驻区**（既防注入又保缓存前缀）。

### 13.4 任务执行与资料交错：准入控制（Admission Control）

- 任何新内容（工具结果/资料/用户消息/子代理返回）进上下文前做 **fit 检查**：预估 token → 是否超当前阶段预算 → 超则先压缩/落盘/裁剪，再放入。
- **阶段预留**：
  - Execute 前：确保有空间放目标文件片段/Blueprint（必要时提前 compact）
  - Verify 前：为测试/构建输出预留（走截断 + handle，不整段灌入）
  - 大输出：默认 inline cap（如 2,000 行/50KB）+ spill handle；模型需要细节再按 range 取
- **淘汰优先级（先丢 → 后丢）**：资料原文 → 旧工具输出（变骨架）→ 旧助手解释/寒暄 → 旧检索过程 → （不丢）任务态/证据索引/最近工具结果/最近错误/约束。
- **防"压缩后立刻又溢出"**：压缩后设资料注入限额；连续两次压缩仍超 → 停止检索、缩小范围/降级，不做死循环。
- **防重复**：read/result 缓存 + mtime/hash 校验 + handle 幂等（同资料不重复注入）。

### 13.5 压缩与恢复协议（证据优先）

- **触发**：主动 75% 或阶段边界（不是等溢出）；provider 溢出错误兜底。
- **步骤（确定性优先）**：
  1. 旧工具输出 → 骨架（保留 exit code/首尾关键行/path/handle）
  2. 丢资料原文 → 留卡片 + handle
  3. 旧对话按**固定段摘要**：`Objective / Constraints / Done checklist(状态+证据) / Decisions(含理由) / Evidence index(命令、路径、行号、hash、报错原文) / Files touched / Open questions / Dead ends & attempts / Next step`
  4. 追加 checkpoint 事件（`summary + kept tail + replaced_ids`），**不改写历史事件**
  5. 投影重建上下文（稳定前缀 + 摘要 + 最近原文）
- **不压清单**：已执行命令的关键原始输出、错误原文、路径/偏移/行号、hash/指纹、升级记录、用户约束。
- **摘要复用主前缀**（§8 `shared_prefix`）；摘要输出预算 `max(0.8×reserve, W/8)` 防膨胀。
- **恢复**：重启/重载 = 从文件重建投影（不靠记忆）：`PLAN.md`、`evidence.jsonl`、`DECISIONS.md`、checkpoint 事件；续跑前先重读 Done 清单与未决问题；每轮更新 `[STATE]`。

### 13.6 指标与场景测试

- **指标**：`context_utilization`（每请求 prompt tokens / W）、`compaction_count`/压缩比、`evidence_survival`（压缩后证据索引完整率，目标 100%）、`retrieval_tokens/task`、`tokens_per_success`、`overflow_count`（目标 0）、`task_state_loss`（目标 0）、`cache_read` 占比（§8）。
- **场景测试（mock provider，M1 起进 CI）**：
  1. 100 轮 + 每轮注入长文档检索 → 永不溢出；任务答案正确；证据索引完整。
  2. 一次 2MB 工具输出 → 只进摘要 + 句柄；按需读 range 成功。
  3. 压缩后继续任务 → 与原会话连续运行的关键状态一致（Objective/Done/证据/未决问题）。
  4. 子代理返回超长 → 被裁成 memo + cards，主上下文不膨胀。
  5. 连续压缩仍超 → 触发降级（停检索/缩范围）而不是死循环。
  6. 资料注入后 system/tools 前缀 hash 不变（缓存不破）。

### 13.7 Tea 落地（crates / 里程碑）

- `tea-context`：`TokenBudget{meter, admission, thresholds 60/75/85/95}`、`EvidenceCard`/`EvidenceLedger`、`ArtifactStore{handle, mtime, hash, ttl}`、`CompactPlan`、`Projection`、`volatile_tail()`（与 §8 共用）。
- `tea-knowledge`：检索 → 卡片化 → Evidence Ledger / Artifact Store / `.tea/notes/*.md`。
- `tea-tools`：inline cap + spill + `read_handle(range|query|search)`。
- `tea-session`：持久化 checkpoints/evidence/artifacts/state，重载重建投影。
- 里程碑：M1 预算表 + 证据卡 + 75% 主动压缩 + 场景测试 1/2/3；M2 阶段预留 + 子代理研究 + 降级路径；M3 全文索引/handle 查询/证据冲突标记；M4 评测指标与基准。
- **反目标**：不把整页文档/长日志灌进主上下文；不到 95% 才压缩；不压证据；不让检索挤掉任务态；不重复拉同一资料。

---

## 14. 还需要修改/补充什么（差距清单与下一步，2026-12-25）

> 诚实评估：文档（§0–§13）已覆盖原则与机制，但**还缺可执行规格与验证**；而且已接近"过度规划"的边界——建议做完本节列出的 P0 规格后立刻开工 M0，用实测数据回头校准。

### 14.1 先修正文档内不一致（不新增内容）

| 项 | 现状 | 应改为 |
|---|---|---|
| 顶部「状态」与 §7.6「稀疏仓」 | 克隆/清理仍在进行，§9 多行还写「稀疏」 | 等 openclaw/hermes 克隆完 + 11 仓清理后，更新为最终状态与 44 仓核验表 |
| §5 Workspace / M0–M4 | 写于 §7–§13 之前，crate 列表与里程碑散落在 §7.5/§8.7/§10/§11.5/§12.5/§13.7 | 合并为一份权威「Tea 架构 v2 + 里程碑总表」（采用 14.2 的统一 crate 表） |
| §9 审计表「可弥补」列 | 只引用 D1–D14 | 增补 D15–D24 映射（或标注可由同机制覆盖） |
| 多处重复 | §4/§10/§12/§13 有少量重复原则 | 原则只留一处，其余引用 |

### 14.2 还缺的设计章节（按优先级）

**P0（不写清就无法动手或会返工）：**
1. **事件日志 schema + 崩溃恢复**：事件类型全集（session/turn/step/message/tool_call/tool_result/approval/compaction/checkpoint/evidence/usage/error/state）、字段（id/seq/parent_id/ts/durability）、fsync 语义、重启恢复（未结算 tool_call、未知副作用、孤儿进程清理、重放幂等）。
2. **权限 / 沙箱规格**：规则语法（action/resource/effect、last-match、deny 优先）、路径 canonicalize + symlink 逃逸、shell 解析（子命令分解、动态执行拒绝、不可解析需整体审批）、**Windows 实现（Job Object / 受限令牌 / ACL）优先**、Linux bwrap/Landlock、macOS Seatbelt 后置、审批 UX 与状态机、secret redaction、taint 传播规则。
3. **错误分类 + 重试/升级策略表**：provider 错误（rate limit/超时/5xx/空响应/上下文溢出/签名拒绝）、工具错误（exit≠0/超时/截断/被拒/空结果）、分类→退避→重试上限→升级/降级→attempt_ledger 签名→loop/no-progress 检测；「未知结果」写操作处理。
4. **评测体系**：D1–D24 每项至少 1 个可复跑测试（mock provider + cassette 录制重放）；场景套件（oppi 六场景 + §8 缓存 4 测 + §13 上下文 6 测）；benchmark 适配（Terminal-Bench / SWE-bench Verified / DeepSWE）；指标看板；CI 门禁。
5. **安全威胁模型**：prompt injection（工具/网页/仓库/子代理输出）、恶意 `.tea` 配置/hooks/skills/MCP server、密钥泄露、路径逃逸、命令注入、供应链（skills/MCP/插件）、数据出境；fail-closed 默认值。
6. **Provider 能力矩阵 + 模型路由 + 成本账**：每 provider 的流式工具调用、reasoning 回放、cache 字段/TTL/最小长度、上下文窗口、最大输出、tokenizer、错误码；role→model/effort/temp 配置；fallback/限流；per-session/per-role 用量与费用。
7. **v1 工具集与 schema 冻结**：read/write/edit(search_replace)/apply_patch/shell/glob/grep/todo/skill/read_handle/verify/subagent(+ask?)；每个工具的 JSON Schema、默认超时/截断、并行标记、错误格式（建议 v1 只做 search_replace + apply_patch，hashline 后置）。
8. **配置 / 信任 / 密钥规格**：`.tea/config.toml` 分层与优先级、project trust（不可信仓库禁 hooks/skills/自动 MCP）、env、OS keyring、模型/角色配置示例。
9. **M0 开工清单**：具体文件树、依赖清单、每个 crate 的 trait/struct 草案、验收命令与测试清单。

**P1（M1–M3 前补）：**
- Blueprint schema / Verifier verdict schema / Planner·Coder·Verifier prompt 模板（定长、可测）。
- skills 目录格式与加载规则、MCP 稳定代理契约（`mcp_call`/`tool_search`/`use_tool` 的 schema、快照、熔断）。
- memory 规格（MEMORY.md/USER.md 限额、冻结注入、更新时机、冲突处理）。
- headless JSON 事件协议 + TUI 交互规格（审批弹窗、diff、状态栏、session picker、进度行）。
- hooks/extension 契约（事件、JSON in/out、退出码语义、fail-open/closed）。
- repo map（tree-sitter+PageRank，feature-gated）与 LSP 是否/何时接。
- 可观测性：usage/cost ledger、事件导出、故障排查模式。
- 分发：单二进制、`te doctor` 环境探针、安装说明；互操作（AGENTS.md/CLAUDE.md/SKILL.md 导入、ACP 后置）。

**P2（暂不做）：** PTC/Code Mode、插件市场、多前端（Web/Electron）、多通道、本地推理、多租户/RAG。

### 14.3 必须做实验才知道的未知项（不要拍脑袋）

1. 三家 provider（Anthropic/OpenAI/DeepSeek）缓存：最小可缓存 token、断点行为、TTL、usage 字段实测。
2. tokenizer/usage 估算误差与校准系数（CJK/代码/图片）。
3. 「直接做 vs Blueprint+Coder+Verifier 流水线」的 tokens/耗时/一次通过率对比（决定 §12 分级阈值）。
4. 编辑格式成功率（search_replace / apply_patch / 整文件重写）在本机模型上的实测。
5. Windows Job Object 杀进程树、受限令牌、路径/符号链接逃逸的实测。
6. benchmark 适配成本与可行性（Terminal-Bench/SWE-bench Verified/DeepSWE 的本地离线版）。

### 14.4 统一 crate 表（v1 建议 10–11 个，取代散落列表）

| crate | 职责 | 吸收的旧提案 |
|---|---|---|
| `tea-protocol` | 消息/事件/ToolResult/EvidenceCard/Usage 等纯类型 | — |
| `tea-llm` | Provider trait + OpenAI-compatible/Anthropic 适配、stream/工具调用归一化、reasoning 回放、cache_usage、tokenizer、错误分类 | — |
| `tea-core` | turn/step 内核（lease/seq 事务）、调度（只读并行/写串行）、attempt_ledger、预算、门禁触发 | tea-kernel |
| `tea-context` | PrefixLayout/L0-L3、token budget、projection、compaction、Evidence/Artifact store、handle | tea-repair?（并入 tools） |
| `tea-tools` | Tool trait + 内置工具、edit 格式（search_replace/apply_patch）、truncate/spill、进程管理（Job Object/pgid）、read_handle、subagent 工具壳 | tea-edit、tea-checkpoint(部分) |
| `tea-policy` | 权限规则、审批、taint、secret redaction、sandbox 后端 | tea-sandbox |
| `tea-session` | 事件日志（JSONL+fsync）、resume/fork/rewind、checkpoint、FTS 索引 | — |
| `tea-roles` | RoleRouter(planner/coder/verifier/escalation)、Blueprint、Verifier、子代理编排 | — |
| `tea-knowledge` | 检索/文档/依赖评估/evidence 缓存/notes 文件 | — |
| `tea-cli`（+ `tea-tui` 可拆） | clap CLI、headless JSON、TUI、config、doctor | — |
| `tea-mcp`（M3） | rmcp client、稳定代理/快照/熔断 | — |

> 可选 feature-gated：`tea-repomap`（tree-sitter）。合并原则：v1 先稳定 8–10 个核心 crate，宁可模块内多文件，不滥拆 crate。

### 14.5 需要你拍板 / 默认值（不拍板就按默认）

| 决策 | 默认 |
|---|---|
| 首选 provider/模型 | OpenAI-compatible（DeepSeek 等）+ Anthropic；配置里填 |
| 界面顺序 | 先 headless（`te run`，JSON 事件）→ 再 TUI（ratatui） |
| 存储 | 只追加 JSONL 事件日志 + 可选 SQLite FTS |
| 编辑格式 v1 | search_replace + apply_patch |
| 角色路由默认 | 简单任务关闭、难/高风险任务启用（防 §12.6 的 token 膨胀） |
| 沙箱顺序 | Windows 优先（Job Object + 受限令牌）→ Linux → macOS |
| Hooks / MCP / 子代理 | M3 起 |

### 14.6 下一步顺序（建议）

1. 等后台克隆结束 → 清理剩余 11 仓 git 元数据 → 44 仓完整性核验 → 更新 §0/§7.6/§9 状态（收尾）。
2. 文档冻结：按 14.1/14.4 把 §5 合并为权威「Tea 架构 v2 + 里程碑总表」（引用 §8/§10/§12/§13 即可，不再复制）。
3. **立刻开工 M0**（不要再继续扩写设计）：`tea-protocol` + `tea-llm`(mock + OpenAI-compatible) + `tea-core`(loop/lease) + `tea-tools`(read/write/edit/shell) + `tea-cli`(run --json)；验收 = mock SSE provider 走通一轮 tool-call 回路 + 门禁/截断/取消/恢复测试。
4. 然后按 14.3 的实验回填 §8/§12/§13 的参数（缓存、预算阈值、角色分级），再进入 M1。

---

## 15. 限制会不会影响性能？（成本-收益与护栏，2026-12-25 补）

> 答：**会，但分三类「性能」**：① 运行时开销（本地 CPU/磁盘/进程）——绝大多数门禁近乎零成本；② token/延迟成本——少数「贵」限制（Blueprint+三角色+Verifier、全量测试、主动压缩）可能让简单任务 token/延迟 ×2–4，必须按任务分级；③ 任务成功率（模型表现）——一致性门禁多数提高成功率、减少返工，但过严会误拦/过度规划/假阴性/截断丢信息。**默认开便宜且确定性的门禁，贵的能力按难度/风险分层 + 可覆盖 + 用数据调阈值。**

### 15.1 逐项成本 / 收益

| 限制 | 运行时开销 | token/延迟成本 | 对成功率的收益 | 潜在负面影响 | 默认 / 护栏 |
|---|---|---|---|---|---|
| read-before-edit + mtime | 一次 read（读账本命中时零） | 低 | 防旧内容/误改 | 多一次调用；锁旧版本 | 默认开；读结果缓存 + mtime 失效 |
| verify-before-finish | 跑测试/构建（秒~分） | 低 token、高时间 | 高（防假完成） | 全量测试慢、flaky | 默认开；**目标测试优先** + 超时 + flaky 标记 + 结果缓存 |
| pipefail + 结构化 ToolResult | 近零 | 近零 | 高（防假成功） | 无 | 默认开 |
| 截断 + spill / read_handle | 极低 | **省 token**（正向） | 高（防噪声） | 截断丢关键信息 | 默认开；头尾比例 + handle 可取全 + 截断提示 |
| 缓存前缀 ABI（L0/L1 冻结） | 零 | **省 token/延迟**（正向） | 中（保缓存稳定） | L1 信息冻结到边界；易变信息必须走尾部 | 默认开；压缩/新 turn 边界刷新；测试 prefix_hash |
| 事件日志 + checkpoint | 每次写小量磁盘（ms） | 零 | 高（恢复/审计） | 磁盘 I/O、日志变大 | 默认开；批量 fsync；可选 SQLite 索引 |
| Token 预算 + 主动压缩 | 低 | 压缩时一次摘要 LLM 调用（token/延迟） | 高（防溢出、省总 token） | 摘要丢证据；额外调用 | 75% 主动、确定性 prune 优先、证据不压、`shared_prefix` 复用缓存 |
| ToolPolicy / read ledger / 结果缓存 / dedupe | 微秒–毫秒 | **省 token**（少重复调用） | 中高（防冗余/防错） | 误拦合法操作（缓存过期/规则误判） | 默认开；mtime 失效；deny 可申请越权并记录 |
| attempt_ledger / loop detect | 近零 | 省（防死循环） | 中高 | 误把正常迭代当循环 | 按「错误签名 + 无进展」判据，不按耗时 |
| 审批 + taint + OS 沙箱 | 沙箱毫秒级（容器秒级）；审批有人的等待 | 低 | 高（安全） | 审批疲劳；命令解析误拦合法命令 | 仅不可逆/高风险问；remember 规则 + allowlist；fail-closed 可解释 |
| **Blueprint + Coder/Planner/Verifier 三角色** | 编排开销小 | **贵：token/延迟 ×2–3**（多角色各付上下文、可能打回） | 难任务可靠性高 | 简单任务纯浪费；弱 coder 瓶颈；Verifier 假阴性 | **按任务分级**：trivial 跳过；normal 只做块计划+确定性检查；hard/risky 才全流程；确定性检查先行；Verifier 只审难块；升级阈值 |
| temperature ≈0（写码/校验） | 免费 | 零 | 降方差防跑偏 | 设计阶段用会削创新；reasoning 模型可能忽略 | 只用于 coder/verifier；规划 0.2–0.5 |
| 检索优先 / 知识工具 | 网络延迟 | 有（查询+摘要） | 降幻觉、少造轮子 | 过度检索拖延；查到过时资料 | 查询上限 2–3；evidence 缓存；稳定概念不查；官方源优先 |
| skills/MCP 懒加载 + 稳定代理 | 首次加载延迟 | **省 token**（不灌 schema/正文） | 中高（少噪声） | 漏加载/首次变慢 | 目录匹配提示 + loaded 账本；MCP 会话快照 + 熔断 |

### 15.2 结论：真正可能「拖慢/拖坏」的四类，及对策

1. **分级错误**：在简单任务上开全套流水线 → 慢且贵。→ 任务分级（trivial/normal/hard-risky）+ 每级默认路径 + 预算。
2. **误拦合法操作**：过严命令解析、缓存过期、批准疲劳 → 任务被卡。→ deny 可申请越权并记录、mtime 失效、限次 remember、审批只对不可逆/高风险。
3. **预算/截断过紧**：任务被提前截断、信息被丢 → 成功率降。→ 预算留余量（≥25%）、证据/任务态永不丢、handle 可取全文、连续两次压缩才降级。
4. **贵能力常开**：三角色/全量测试/主动压缩滥用 → token 翻倍。→ 贵能力默认只对 hard/risky；确定性检查（编译/单测/lint）先行挡掉 80% 错误，再上 LLM Verifier。

### 15.3 判断标准（用净效果，不用毛开销）

- 看 **tokens_per_success**（含返工）、**成功率**、**耗时**、**误拦率**、**rework rate**，不要只看单次调用毛 token。
- 多数门禁（pipefail/截断/缓存前缀/去重/读账本）本身**省 token 或近零成本**；贵的是可选流水线。先用基线 A/B（「直接做」vs「分级流水线」）测出各级阈值，再决定默认值。
- 原则：**便宜且确定性的 gate 默认强制；贵的按需分层；一切可观测、可覆盖、可回滚**——限制的目的是净性能（成功率/成本），不是为限制而限制。

---

## 16. 详细规格（P0 补齐，2026-12-25）

### 16.1 事件日志 schema 与崩溃恢复

**存储**：`<data_dir>/sessions/<session_id>/events.jsonl`（每行一事件，追加写）+ `artifacts/` + `checkpoints/`；可选 SQLite FTS 索引（只读派生，可重建）。

**事件信封**（canonical JSON，键序固定，序列化版本固定）：

```json
{"v":1,"id":"evt_01J...","seq":42,"ts":"2026-12-25T01:00:00Z","session_id":"ses_...","parent_id":null,"type":"tool/result","data":{...}}
```

**事件类型全集（v1）**：

| type | data 关键字段 | 是否 fsync |
|---|---|---|
| `session/created` | cwd, model, config_hash, tools_hash, parent_session | 是 |
| `turn/started` | turn_id, input_ref | 是 |
| `step/started` | turn_id, step, role, model | 否（批） |
| `message/user` | content | 是 |
| `message/assistant` | blocks[], usage, stop_reason | 是 |
| `tool/call` | call_id, name, args, policy_decision, parallel_group? | 是（写/不可逆），读可批 |
| `tool/result` | call_id, status(ok/error/timeout/denied/truncated/unknown), exit_code?, preview, artifact?, truncated, duration_ms | 是 |
| `approval/requested` / `approval/decided` | request_id, action, decision, scope | 是 |
| `compaction/checkpoint` | summary, kept_tail_ids, replaced_ids, tokens_before/after, prefix_hash | 是 |
| `evidence/added` | card | 否 |
| `artifact/created` | handle, path, bytes, sha256, mime | 否 |
| `usage/reported` | model, input_tokens, cache_read, cache_creation, output_tokens, cost_est | 否 |
| `error` | scope, code, message, retryable | 是（致命） |
| `attempt/recorded` | signature, count, escalated | 否 |
| `role/handoff` | from, to, blueprint_id | 否 |
| `state/updated` | STATE 摘要 | 否 |
| `session/ended` | reason | 是 |

**fsync 策略**：`always`（默认：turn/step 边界 + 不可逆工具 + approval + checkpoint + session end）；`batch`（每 N 事件或 T ms）；`none`（仅测试）。写前 `seq` 单调、`id` 唯一；读侧拒绝重复/乱序。

**崩溃恢复**：
1. 重启扫描日志 → 重建投影（§13.5）；找到 `tool/call` 没有对应 `tool/result` 的调用：
   - 只读工具 → 可安全重试；
   - 写/不可逆工具 → 标记 `status: unknown`，**不自动重试**；先验证状态（stat/hash/read/git diff）再决定，或向用户报告；
2. 孤儿进程清理：tool/call 记录 `pid/job_id/start_time`；重启时若该 pid 仍存活且 start_time 匹配 → 杀进程树（Job Object/pgid）；
3. 重放幂等：结果按 `call_id` 索引；重放跳过已完成调用；
4. 序列守卫：`accepted_sequence` 模式（MiniMax）拒绝陈旧/乱序输入；
5. fork/rewind：fork = 复制前缀事件到新 session（记录 `parent_session`）；rewind = 追加 `checkpoint` 事件引用回溯点，**绝不删除/改写历史事件**。

### 16.2 权限 / 沙箱规格

**规则模型**：`{action, resource, effect: allow|ask|deny, scope: managed|project|user|session|agent, reason?}`。
- action：`fs.read/fs.write/fs.delete`、`shell.exec`、`net.http`、`mcp.call`、`tool.<name>`；
- resource：路径 glob（先 canonicalize）、命令模式、URL host glob、工具名；
- **求值顺序（安全优先）**：managed deny > managed ask > 任一 deny > ask > allow > 默认（按模式：read-only / workspace-write / full-access）。
- 批准粒度：`allow_once` / `allow_session` / `allow_always(project)` / `deny_with_feedback`，写事件日志；无人应答 → **deny（fail-closed）**。

**路径**：workspace root 会话开始固定；canonicalize（解析符号链接）后匹配；逃逸 → deny；保护路径（`.git/`、`.tea/`、配置、`~/.ssh`、凭据、系统目录）写入/读取需 ask；写操作先查 symlink 目标。

**Shell**：AST 解析整串命令（子命令分解、管道重定向）；每个子命令按规则检查；动态执行（`eval`、`$(...)`、反引号、`sh -c` 嵌套）→ ask/deny；不可解析 → 整串 ask 且不可 remember；`rm` 破坏性 → ask 或 trash 重写；`sudo`/提权 → 默认 deny。写路径越界 → ask。

**OS 沙箱后端**（`trait Sandbox { fn spawn(&self, cmd, policy) -> Child }`，在进程 spawn 处强制）：
| 平台 | v1 实现 | 能力 |
|---|---|---|
| **Windows（优先）** | Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 等，杀进程树、内存/CPU 限制）+ 受限令牌/低完整性 + 临时目录 ACL | cwd 限制、路径检查在工具层；网络策略 best-effort |
| Linux（M4） | bwrap（namespaces）+ Landlock；seccomp 可选 | 只读根、绑定 workspace、无网络可选 |
| macOS（M4） | Seatbelt（sandbox-exec profile） | 文件/网络限制 |
| 不可用 | 降级：明确提示「isolation unavailable」，要求显式确认 / 仅 policy 约束 | fail-closed 默认 |

**审批 UX**：弹窗/CLI 提示展示 `action + resource + 理由 + 预览（如 diff/命令）`；持久化 remember 需用户确认 scope；审批结果与理由进事件日志。
**Secret**：凭据存 OS keyring（`keyring` crate）或 env；项目配置禁止明文 key；日志/工具结果做 pattern redaction（`sk-...`、`ghp_...`、AWS key、用户标记的 secret env）；子进程默认不继承全部 env，只传 allowlist + 所需变量。

### 16.3 错误分类 + 重试 / 升级策略

| 类别 | 例子 | 重试？ | 退避/上限 | 动作 |
|---|---|---|---|---|
| 限流 | 429, Retry-After | 是 | 按 Retry-After（上限 15 min）；≤3 | 仍失败 → fallback provider |
| 网络/5xx 瞬时 | TLS reset、timeout、500/502/503 | 是 | 1/2/4/8s+jitter，cap 30s；≤3–5 | 只对幂等请求；失败→fallback/上报 |
| 鉴权/权限 | 401/403 | 否 | — | 立即上报，不重试 |
| 请求错误 | 400 参数/上下文格式 | 否 | — | 修请求/修 schema |
| 上下文溢出 | context_length_exceeded | 否（原样） | **压缩后重试 1 次** | 仍超 → 缩范围/降级 |
| 输出截断 | finish_reason=length | 可选续写 ≤1 | — | 工具参数截断 → 视为无效调用 |
| 空响应 | empty content | 是 | ≤2 | 仍空 → 报错 |
| 工具调用 JSON 非法 | 截断/坏 JSON | 修复优先 | 重问 ≤1 | `repair`（补全括号/配对/别名），失败把错误给模型 |
| 模型拒绝 | 安全/策略拒绝 | 否 | — | 上报，不绕过 |
| 工具非零退出 | exit≠0 | **不自动** | — | 结果交模型；同签名失败 ≥2 → 升级 |
| 工具超时 | timeout | 视幂等 | — | 杀进程树；只读可重试；写操作标 unknown |
| 写操作未知结果 | 超时/断连 | **禁止** | — | 先验证状态（stat/hash/git diff）再决定 |
| 循环/重复 | 相同 tool+args 3 次 / A-B-A-B / 20 次同调用 / 40 步无文件变化 | 否 | — | 警告→注入提醒→停该工具/停 turn，输出 blockers |
| 预算 | tokens/time/tool 次数 70%/85%/100% | — | — | 70% 提示、85% 强制压缩/收敛、100% 硬停并给状态摘要 |

**升级阶梯（D3）**：L0 同参重试（≤1 次）→ L1 改参数/换工具 → L2 换角色/升级强模型（coder→verifier/planner）→ L3 重规划（换方案）→ L4 降级交付（部分结果 + 未完成清单 + 阻塞原因）。每层失败 ≤2 强制升层；记录 attempt_ledger 签名（`hash(tool, normalized_args, error_code)`）。

### 16.4 v1 工具集与 Schema 冻结

**v1 工具（12 个）**：`read`、`write`、`edit`（search_replace，唯一匹配；错误含 closest-line hint；返回带行号 diff ≤3k 字符）、`apply_patch`（Codex 语法；预检全补丁→原子提交）、`shell`（默认前台 120s；60s 软阈值转后台；上限 600s；输出落文件，inline 2,000 行/50KB 头尾截断；进程树杀）、`job`（list/output/wait/kill）、`glob`、`grep`（默认 100 匹配、行截 500 字符）、`read_handle`（range/query/search）、`todo`、`skill`（加载 SKILL.md 正文）、`verify`（跑配置的 build/test/lint 套件并返回结构化结果）。M3 加：`web_fetch`、`subagent`、`tool_search`/`use_tool`、`mcp_call`。

**约定**：
- 工具名/参数 canonical；别名表（`file_path→path`、`old_text→old_string`、`cmd→command`）；未知参数报错必须列出全部允许参数（oppi）。
- 元数据：`read_only`、`parallel_safe`、`irreversible`、`timeout_default`、`exposure`（direct/deferred/hidden）。
- 工具 schema 与会话 `tools_hash` 绑定；会话内冻结，变更只能在新会话/压缩边界（§8）。
- 结果统一 `ToolResult{call_id,status,exit_code?,stdout_handle?,stderr_head?,preview?,truncated,artifact?,duration_ms}`。
- 工具描述短而精确（目标：system+tools 起步 ≤1.5k token）。

### 16.5 配置 / 信任 / 密钥规格

- 位置：内置默认 < 用户 `~/.config/tea/config.toml`（Windows `%APPDATA%\tea\config.toml`）< 项目 `.tea/config.toml`（仅 trusted）< 环境变量 `TEA_*` < CLI flags；**managed policy**（`/etc/tea/policy.toml`、`%ProgramData%\tea\policy.toml`）只管权限，只能收紧不能放宽。
- 项目信任：首次进入目录询问「信任该工作区？」；**untrusted** 时忽略项目 config、hooks、skills、自动 MCP 配置，只允许内置工具 + 用户级配置；信任名单存用户配置。
- 配置片段（TOML）：
```toml
[model]
provider = "deepseek"            # deepseek | openai-compatible | anthropic
base_url = "https://api.deepseek.com"
model = "deepseek-chat"
api_key_env = "DEEPSEEK_API_KEY"
max_output_tokens = 8192
temperature = 0.0

[roles.planner]  # 可省略 → 用 [model]
[roles.coder]
[roles.verifier]

[permissions]
mode = "workspace-write"         # read-only | workspace-write | full-access
# [[permissions.rules]] action="shell.exec" resource="*" effect="ask"

[cache]
enabled = true
ttl = "5m"

[mcp.servers]  # M3
```
- 密钥：env 或 OS keyring（`te auth set <provider>`）；不写明文进项目文件；redaction 规则可扩展；`te doctor` 检查 env/keyring/模型连通/沙箱可用性。

### 16.6 安全威胁模型

| 资产 | 威胁向量 | 缓解 |
|---|---|---|
| 源码/配置 | prompt injection：网页、工具输出、仓库文件、子代理返回、MCP、skill 文本 | 外部内容信封 + taint（剥离 owner 权限）；指令/数据分离；绝不写 system/L1；副作用需审批；剥特殊 token |
| 密钥/凭据 | 日志泄露、子进程 env、外发请求 | keyring/env-only；redaction；env allowlist；网络 egress 规则；secret 值 taint |
| 工作区外文件 | symlink 逃逸、路径穿越、TOCTOU | realpath + 前后校验；拒绝逃逸；保护路径；沙箱 cwd/只读根 |
| 命令执行 | shell 注入/解析缺口、动态执行 | AST 解析逐子命令；动态执行 ask/deny；不可解析整串 ask；禁 `shell=true` 做文件操作；沙箱 |
| 供应链 | 恶意 MCP server、skill、plugin、repo hooks | allowlist + manifest；trust gate；最小权限；fail-closed |
| 资源耗尽 | 死循环、巨型输出、fork 炸弹 | budget/loop 检测、进程树/Job Object 限制、输出 cap |
| 数据出境 | 云端分类器/遥测/第三方 MCP | 默认关闭云分类与遥测；出网白名单；显式同意 |

**fail-closed 默认**：无人应答 → deny；缺配置 → workspace-write；沙箱不可用 → 明确告知并降级（要求显式 --allow-unsandboxed）；不可信仓库禁 hooks/skills/自动 MCP。

### 16.7 评测体系（D1–D24 每项有测试）

| 层 | 内容 |
|---|---|
| 单测 | 每 crate：编辑匹配/截断/预算/策略/前缀 hash/token 估算 |
| 场景（mock provider） | 工具回路、只读并行/写串行、取消、spill+read_handle、压缩证据存活、缓存前缀稳定（§8.4）、上下文预算阈值（§13.6 六场景）、ToolPolicy 门禁、角色流水线（脚本化 planner/coder/verifier）、错误/重试/升级、崩溃恢复（中途 kill）、孤儿进程清理、沙箱逃逸尝试、skill/MCP 懒加载与熔断 |
| 录制回放 | 真实 provider 流录成 cassette（SSE 事件），离线重放；模型/协议回归 |
| 基准（可选） | Terminal-Bench 2.1/4.1、SWE-bench Verified、DeepSWE 的子集适配；同模型同 effort 对照 |

**D → 测试映射（最低要求）**：D1→压缩证据存活+长会话；D2/D14→claim-without-evidence 应为 0；D3→重试升级/循环；D4/D19→停止门禁；D5/D17→工具错误/截断/exit code；D6→约束 gate（违反被拦）；D7/D24→注入/逃逸/审批；D8→记忆注入与限额；D9→输出配额；D10→工具计算；D11→文档/探针；D12→大输出句柄；D13→并发/进程树；D15/D16→工具调用计数/去重；D18→skill/MCP；D20→diff scope 越界拦截+改测试审批；D21→引用校验；D22→rewind/根因；D23→探针/假设清单。
**CI 门禁**：`cargo fmt --check`、`cargo clippy -D warnings`、`cargo test`、缓存 4 测、上下文 6 测、安全用例。指标：`tokens_per_success`、成功率、`cache_read` 占比、误拦率、返工率、`claim_without_evidence=0`。

---

## 17. Provider 适配规格：OpenAI-compatible + Anthropic（DeepSeek 主适配）

**Trait**：

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken)
        -> Result<EventStream, LlmError>;
    fn capabilities(&self, model: &str) -> ModelCaps;
}
```

**双协议（wire codec）**：
1. **OpenAI-compatible `/chat/completions`**（DeepSeek 主适配；同时解析 GPT 等任何 OpenAI 兼容模型）：SSE delta → canonical 事件；工具调用 `delta.tool_calls[].function.arguments` 增量累积；`reasoning_content`/`reasoning` 透传为 `Reasoning` 块；usage（DeepSeek：`prompt_cache_hit_tokens`/`prompt_cache_miss_tokens`；OpenAI：`prompt_tokens_details.cached_tokens`）；finish_reason 映射（stop/length/tool_calls）。
2. **Anthropic Messages `/v1/messages`**（Claude Code 同款 API）：`x-api-key` + `anthropic-version`；SSE 事件解析（message_start / content_block_start|delta|stop / message_delta / message_stop）；content blocks：text / thinking(+signature) / tool_use / tool_result；`input_schema`；`cache_control`（最多 4 断点）；usage：`input_tokens`/`output_tokens`/`cache_creation_input_tokens`/`cache_read_input_tokens`。

**模型注册表**：`ModelCaps{wire, context_window, max_output, supports_tools, parallel_tool_calls, reasoning_replay, cache_breakpoints, cache_min_tokens, cache_ttl, tokenizer, default_temp}`。
- 内置 `deepseek` profile（主适配，写死经核实的默认值 + 可覆盖）：endpoint/base_url、模型名、上下文/输出上限、`deepseek-reasoner` 推理字段回放、cache 命中字段、工具调用格式；
- 内置 `anthropic` profile（Claude 系列：cache 断点、thinking 签名、工具格式）；
- `openai-compatible` 通用 profile：从配置/API `models` 获取；GPT 等按通用字段解析，不承诺专属优化。
- 未知模型：最小通用能力 + 从 `usage`/`context_length` 错误中学习；用户可配置覆盖。

**归一化事件（canonical）**：`TextDelta`、`ReasoningDelta`、`ToolCallStart/ArgsDelta/ToolCallDone`、`Usage`、`Finish{reason, raw}`、`Error{class, retryable}`；工具参数 JSON 累积 + 截断修复（`tea-repair`）。
**错误映射**：HTTP/流错误 → `LlmError{RateLimit, Auth, BadRequest, ContextOverflow, Server, Timeout, Transport, Refusal, Unknown}`；重试分类见 §16.3。
**角色路由 + 成本账**：`[roles.*]` → `(provider, model, effort, temperature, max_output)`；fallback 链；每请求记录 `usage`（含 cache 字段）+ 估算 cost（价格表可配）；`te stats` 汇总。
**隐私**：默认不发遥测；日志中 redact key；可选 `--offline` 禁网。

---

## 18. P1 规格（Blueprint/Verifier/契约/协议，摘要）

- **Blueprint schema**：`{id, goal, constraints[], interfaces[{name, kind, signature, types, invariants, errors}], blocks[{id, file, deps[], spec, tests[{name,input,expect}]}], acceptance[{id, check_cmd, expect}], risks[]}`；蓝图需通过 Planner 自检 + 可选 Verifier 预审；接口锁定（变更走评审）。
- **Verifier verdict schema**：`{verdict: PASS|FAIL|BLOCKED, checklist:[{item, ok, evidence}], issues:[{severity,file,line,message,repro}], commands_run:[{cmd,exit_code,output_head}], notes}`；失败必须带证据+最小复现；不改代码、不改测试。
- **角色 prompt 模板**（短、固定）：Planner（拆解/接口/验收，输出 Blueprint JSON）；Coder（只按蓝图写块+单测，temp≈0，不改接口）；Verifier（只读校验，输出 verdict）；Escalation（Coder 2 次失败/V 否决 → 强模型重写该块或 Planner 重设蓝图）。
- **Skills 契约**：`SKILL.md` frontmatter `{name, description}`（+可选 triggers/disable）；目录含 `references/`/`scripts/` 可选；catalog 条目只含 name+description+location（排序冻结在 L1）；`skill` 工具加载正文到尾部；loaded 账本；第三方 skill 由 trust 控制 + 外部内容 taint。
- **MCP 契约**：`[[mcp.servers]]{name, command/args/env | url, auth, allow_tools, timeout}`；稳定代理 `mcp_call(server, tool, args)` + `tool_search`/`use_tool`；工具清单会话快照（server 断线只标 unavailable，不删 schema）；命名空间 `mcp__server__tool`；per-server 超时/重试上限/熔断；输出 taint。
- **Memory 规格**：`MEMORY.md`（项目，≤4,000 字符）+ `USER.md`（用户，≤2,000 字符）；会话开始冻结注入 L1；更新经 memory 工具/`/remember`，写前扫描/注入检查、原子写、保留 backup；冲突需显式确认；可选用后台 review 写回（不进热路径）。
- **Hooks 契约**：事件 `PreToolUse` / `PostToolUse` / `PostToolUseFailure` / `UserPromptSubmit` / `SessionStart` / `SessionEnd` / `Stop` / `PreCompact` / `PostCompact`；stdin JSON → stdout JSON；退出码 0=allow，2=block（stderr 反馈模型），其他=error；默认 fail-open 仅对观察类，阻断类 fail-closed；仅在 trusted 项目启用。
- **Headless 协议**：`te run --json [--output-schema F]` 输出 NDJSON 事件镜像（含 turn/step/tool/approval/usage/final）；`te exec` 非交互；退出码 0/1/2/124；每事件 `seq` 可续读。
- **TUI 规格（ratatui+crossterm）**：布局=状态栏（模型/模式/tokens/cache/预算）+ 时间线（消息、工具调用、diff、审批卡片）+ 输入框；键位（Enter 发送、Ctrl+C 中断、Ctrl+O 展开、Ctrl+P 命令、Ctrl+L 模型、Ctrl+S 会话、Tab 切模式）；流式渲染 [STAGE]/[TOOL] 进度；审批弹窗展示 action/resource/预览。
- **Repo map / LSP**：`tea-repomap` feature-gated（tree-sitter + PageRank + token 预算，Aider 思路）M3 可选；LSP v1 不接（用 grep/glob；后续接只读诊断）。
- **可观测性/分发/互操作**：事件日志即审计；`te stats`；默认零遥测；单二进制；`te doctor`（OS/沙箱/网络/keyring/配置探针）；`te init` 生成项目配置；读取 AGENTS.md/CLAUDE.md/SKILL.md；MCP 配置兼容常见 JSON；ACP 后置。

---

## 19. 决策记录（ADR）与判定依据

**判定框架**：每个选型必须写清——① 问题；② 候选；③ 准则与权重（正确性/可靠性、token 成本、延迟、实现复杂度、维护性、生态成熟度、可测性、平台兼容、许可与安全）；④ 证据来源（§9 审计、公开文档、实测数据可复跑）；⑤ 决定；⑥ 复评触发条件。**没有证据的选项不进入决定；未知项先做实验（§14.3）再定。**

| ADR | 决策 | 候选 | 判定依据（证据） | 复评触发 |
|---|---|---|---|---|
| 01 | 语言 Rust | Rust/Go/Zig/TS | 用户硬约束；codex/goose/grok-build/forgecode/openinterpreter 实践；单二进制+内存安全+跨平台 | — |
| 02 | workspace 10–11 crate | 少(3–5)/中(10–11)/多(50+) | codex ~100 过重、mini-swe-agent 极简可审计、forgecode 25、goose 多 → 取中 | 编译时间 > 5min 或 crate 边界频繁变动 |
| 03 | 持久化：JSONL 主 + SQLite FTS 可选 | JSONL/SQLite/两者 | pi/dsh/codex/opencode 均 JSONL 事件日志；SQLite 查询方便但迁移重（dsh/opencode 教训）→ JSONL 主，SQLite 仅索引可重建 | 会话搜索慢/日志 > 100MB |
| 04 | 编辑格式 v1：search_replace + apply_patch | 整文件/SEARCH-REPLACE/apply_patch/hashline/udiff | Aider 14 格式维护重且停滞；oppi diff-on-edit 有效；swe-agent lint 门控；hashline 新、风险高 → 2 种 + 后置 hashline | 编辑失败率 > 5% 或模型擅长 hashline |
| 05 | v1 工具 12 个（§16.4） | 极简(4)/中(12)/多(30+) | oppi 4 工具开销 ~820 token 有效；opencode/pi 工具集；控制 system+tools ≤1.5k 起步 | 任务成功率或 token 基线偏差 |
| 06 | Shell：120s 前台、60s 软转后台、上限 600s、Job Object 杀树 | 无超时/300s/120s | oppi：无超时吃预算、超时杀后台失败；opencode 120s 转后台；grok block_until 30s → 取 120/60/600 | 长任务失败率或后台服务被杀 |
| 07 | 权限优先级 deny > ask > allow；默认 workspace-write；无人应答 deny | last-match/deny-first | opencode last-match 易误放；codex/dsh 预设+沙箱 → 安全优先 deny-first + fail-closed | 误拦率 > 5% |
| 08 | 沙箱顺序 Windows→Linux→macOS；v1 Windows Job Object + 受限令牌 | 先 Linux/先容器 | 用户环境 Win11；codex windows-sandbox / dsh 平台实现；Windows 缺 Job Object 导致孤儿进程（本会话证据） | Linux/macOS 用户增多 |
| 09 | 前缀布局 L0/L1 冻结 + L2 尾部 + 4 断点 | 动态注入/尾部注入 | §8.4 provider 缓存机制；Hermes/OpenClaw/Kilo 同款；缓存测试可验证 | cache_read < 80% |
| 10 | 压缩：9 段固定 + 确定性 prune 先 + shared_prefix | LLM 摘要/确定性摘要/混合 | opencode/MiniMax/pi 结构；Hermes 50% 触发；证据必须保留（D1） | 压缩丢证据或压缩后溢出率高 |
| 11 | 角色路由：简单任务关闭，hard/risky 启用 | 全开/全关/分级 | §12.6 成本 ×2–3 风险；MiniMax/DeepSeek 实验待测（§14.3）；先分级 | A/B 数据显示流水线净收益 |
| 12 | temperature：coder/verifier 0–0.2；planner 0.2–0.5 | 0/0.2/0.7 | DeepSeek 写码确定性建议；reasoning 模型可能忽略需实测；低温防跑偏 | 实测多样性导致的设计失败 |
| 13 | 数据目录：用户数据目录 + 项目 `.tea/` 配置 | 全部项目内/全部用户目录 | 隐私与多项目隔离；项目配置需 trust | — |
| 14 | 协议顺序：Headless NDJSON → TUI → ACP/MCP | TUI 先/headless 先 | dsh/codex 的 headless 可测性；MVP 先跑通闭环 | — |
| 15 | 依赖：tokio, reqwest(rustls), serde/serde_json, schemars, clap, ratatui/crossterm, tracing, ignore, globset, grep-searcher, similar, rusqlite(可选), rmcp(M3), keyring, windows-sys, nix, sha2, uuid, time | 各生态 | codex/goose/forgecode/opencode Cargo 依赖对照；license 与维护度 | 依赖 CVE/停更 |
| 16 | Token 计量：usage 锚定 + chars 估算 + 校准系数 | tokenizer 全量/usage 锚定 | Hermes/Moltis/Vibe 均用 usage 锚定 + 估算；DeepSeek tokenizer 可后接 | 估算误差 > 10% |
| 17 | 测试：mock provider + cassette + 场景 + CI 门禁 | 单测/整体 | oppi 场景测试、claw-code mock Anthropic parity、dsh 快照测试 | 基准/回归失败 |
| 18 | 安全：外部内容 taint + 信封；不可信仓库禁 hooks/skills；fail-closed | 仅 prompt 约束/机制化 | openclaw taint、dsh 沙箱、D7/D24 | 注入或逃逸用例失败 |
| 19 | Provider 协议：OpenAI-compatible 为主（DeepSeek 主适配）+ Anthropic Messages | 单协议/双协议 | 用户要求可接 OpenAI 与 Claude Code API；DeepSeek 为主；两协议覆盖主要生态 | 新 provider 文档变化 |
| 20 | 「最优解」的裁决方式：ADR + 实验数据 + 复评 | 拍脑袋/固定 | §14.3 实验项 + CI 指标；每次重大偏差重开 ADR | 指标越阈 |

**评审规则**：任何未列出的新选择，先在 PR/设计中写 ADR 条目（问题/候选/准则/证据/决定/复评触发）；无证据的「我觉得更好」无效，需先补实验或引审计依据。

---

## 20. M0 开工清单（可直接照做）

**文件树**：

```
tea/
  Cargo.toml                       # workspace, resolver=2, members=crates/*
  rust-toolchain.toml
  crates/
    tea-protocol/src/{lib.rs,message.rs,event.rs,tool.rs,usage.rs}
    tea-llm/src/{lib.rs,provider.rs,openai_compat.rs,anthropic.rs,sse.rs,caps.rs,mock.rs,error.rs}
    tea-core/src/{lib.rs,kernel.rs,step.rs,budget.rs,attempt.rs,dispatch.rs}
    tea-tools/src/{lib.rs,tool.rs,read.rs,write.rs,edit.rs,shell.rs,truncate.rs,artifact.rs}
    tea-cli/src/{main.rs,run.rs,config.rs}
  tests/scenarios/{tool_loop.rs,cancel.rs,truncate_spill.rs}
```

**M0 范围**：protocol + llm（OpenAI-compatible + mock；Anthropic 解析做基础版）+ core（step loop、取消、预算、attempt_ledger 雏形）+ tools（read/write/edit/search_replace/shell/truncate/artifact）+ cli（`te run --json`，含事件日志 JSONL）。**不做**：TUI、角色流水线、MCP、沙箱（M2/M4）、skills。

**里程碑验收（命令即判据）**：
1. `cargo test -p tea-protocol`：事件/消息/ToolResult/EvidenceCard 序列化往返；seq 单调。
2. `cargo test -p tea-llm`：mock SSE 回放；OpenAI-compatible 流解析（文本/工具调用/usage/错误）；Anthropic 流解析基础；错误分类映射。
3. `cargo test -p tea-core`：① user→tool_call→tool_result→final 完整回路；② 只读并行/写串行；③ 取消（CancellationToken）；④ 预算/循环停止；⑤ 上下文溢出→压缩重试；⑥ `cmd | tail` 假成功被结构化拦截（exit_code 保留）。
4. `cargo test -p tea-tools`：edit 唯一匹配/失败提示；apply_patch 原子预检；截断 head/tail；spill handle + read_handle；shell exit code/stderr/timeout（Windows Job Object 杀进程树测试）。
5. `cargo run -p tea-cli -- run --json --provider mock --task "..."`：输出 NDJSON 事件流（session/created → turn → step → tool/call → tool/result → message/assistant → session/ended）；`te doctor` 输出环境探针。
6. 事件日志落盘 → 中途 kill → 重启可重建投影并标记 unknown 工具调用（崩溃恢复用例）。

**依赖（M0）**：tokio、tokio-util、futures、reqwest(rustls,json,stream)、eventsource-stream、serde、serde_json、schemars、async-trait、clap、tracing、tracing-subscriber、thiserror、anyhow、sha2、uuid、time、ignore、globset、grep-searcher、similar、windows-sys（Windows Job Object）。可选：ratatui/crossterm（M2）、rusqlite、rmcp（M3）。

---

## 21. 全量克隆后的补充审计（2026-12-25）

> 全量克隆完成后对先前 sparse 仓复审，**修正 §7.3/§9 的旧结论**并补充可借鉴机制；「借鉴」列对应 §4 的 D 编号。21.5 为 openclaw / hermes-agent 全量审计（openclaw 为 HEAD 9deb3f787 全量工作树）。

### 21.1 oh-my-pi

**新增（全量可见）**：
- Loop：`packages/agent/src/agent-loop.ts`（4,548 行）管流式/工具配对/abort；steering/follow-up 队列；上限 `MAX_PAUSED_TURN_CONTINUATIONS=8`、`MAX_CUT_TOOL_CALL_CONTINUATIONS=3`、`MAX_SOFT_TOOL_ESCALATIONS=3`；重试在 ai 层。`coding-agent/src/session/agent-session.ts` 20,736 行编排器；子代理 `task/`（默认并发 32、可配深度、worker threads）；`advisor/` 第二模型被动审查（`immuneTurns=3`，severity 唤醒）。
- 工具 30 个（`tools/builtin-names.ts`）：read/bash/edit/write/ast_edit/ast_grep/eval/task/wait/todo/ask/lsp/debug/github/gitlab/web_search/checkpoint/rewind/memory/manage_skill…；编辑三模式（old/new、apply_patch、**hashline** `[path#4HEX]`）；read 3,000 行/50 KB、artifact spill 16 MB；**内嵌 bash 5.3**（持久状态）、timeout 默认 300 s、60 s 自动转后台、`wait` 轮询；Windows 用 Job Object（`crates/shell/src/sys/spawn/windows.rs`、`sys/job.rs`）。
- 压缩：7 种方法（`compaction/registry.ts`：remote/soft/handoff/shake/spotlight/smolscan/snapcompact）；`DEFAULT_RESERVE_TOKENS=16384`、摘要 ≤min(0.8×reserve,16384)、6 触发；`pruning.ts`：protect 40,000 tokens、min savings 20,000、≥50 token、保护 skills/plan、cache-lookback（Anthropic 20）+ `cacheWarmSuffixTokens`；`shake.ts` 本地评分分阶段 elision + 恢复 artifact；branch-summary 条目；实验 `context_notes`(16,384B)、`new_context`、`history://current/full`。**默认 yolo、无 OS 沙箱**。
- Crates：`omp-shell`（内嵌 shell/VM/coreutils）、`omp-edit`、`omp-xfs`、`omp-ast`、`omp-iso`、`omp-vcs`、`omp-web`…（~13，N-API）。
**纠正**：SQLite 不是 transcript（JSONL 权威 + SQLite 索引）；mnemopi 可选默认关；shake 是本地 recency/kind 评分（语义排序在 spotlight）；无 OS 沙箱；默认 yolo 危险。
**借鉴**：pruning.ts→D1/D12/D16；shake.ts→D1/D3/D12；branch-summarization→D1/D21；compaction/output-budget→D10/D19；edit+hashline→D2/D5/D22；auto-background/tool-timeouts→D5/D13/D12；approval/bash-approval-policy→D6/D24/D5；agent-loop→D17/D3/D5；crates/shell Job→D13/D5；advisor→D2/D14；builtin-names→D15/D18。
**不抄**：80k 行 Rust shell/VM、snapcompact/smolscan、25 搜索后端、browser/desktop/debugger/Ghidra、60+ providers、20k 行 session 类、provider-native compaction 首发。

### 21.2 kilocode

**新增**：`packages/opencode` = 全 runtime/server/TUI（`@kilocode/cli`）；`packages/core` = Effect+Drizzle SQLite 数据层；`kilo-vscode` spawn `bin/kilo serve`（HTTP+SSE+密码）；`kilo-gateway` 是鉴权/计费非 harness；`kilo-sandbox` = `@anthropic-ai/sandbox-runtime`（Seatbelt/bwrap+seccomp+network relay；**默认关、Windows 不支持、Seatbelt 只限写不限读**）；`kilo-memory` Markdown + byte-budget 索引（`context_not_instruction` 包裹）；`kilo-indexing` = LanceDB/Qdrant RAG。
- Context epoch：`packages/core/src/session/context-epoch.ts`（`baseline/snapshot/baseline_seq`）；typed sources（`core/environment`、`core/date`）；delta 以 durable `ContextUpdated` 消息发布；仅 compaction 替换 baseline；不可用源保留旧快照。
- 压缩：`PRUNE_PROTECT=40_000`、`PRUNE_MINIMUM=20_000`、keep 25%（clamp 2,000–15,000）、`tail_turns=2`、摘要 tool 截 2,000 字符、保护 skill；`COMPACTION_BUFFER=20_000`、1.3× 估算、preflight、payload prune 1.25 MB；摘要 5 段（Objective/Important Details/Work State/Next Move/Relevant Files）。
- 权限 last-match；Bash tree-sitter 解析（只掩码可证惰性操作符、解析失败 fail closed）；保护 `.kilo/.kilocode/kilo.json/opencode.json/AGENTS.md`；permission reply 收敛（先存规则再回复）；revert/unrevert per-message + 文件 diff 账；task 子代理 `task_id` 恢复、depth 1、继承父 deny。
- 纠正：`CONTEXT.md` 只是废弃指令文件名；LSP 诊断在 edit/write 后不在 read；snapshot 非真正原子；doom loop 是第 3 次相同调用触发 permission 请求而非无条件停。
**借鉴**：context-epoch→D1/D6/D23/D21；compaction/overflow→D1/D12/D10/D19；llm cache breakpoints→D1/D16；permission+arity+config-paths→D6/D24/D5；revert/snapshot→D2/D22/D20；permission-handler→D6/D24/D13；kilo-sandbox→D24/D7；kilo-memory→D7/D8/D12；task tool→D13/D18/D21；edit/read→D2/D15/D12。
**不抄**：Effect/Drizzle 全栈、多包拆分、500 模型管道、Agent Manager/worktrees/VS Code/JetBrains UI、CodeMode 解释器、LanceDB/Qdrant、TLS network-proxy；现有 sandbox 不完整。

### 21.3 continue / gptme / mistral-vibe

**continue**：状态定论——README 声明 read-only 不再维护，last commit 2026-07-20（最终 2.0.0）。真 loop 在 CLI `extensions/cli/src/stream/streamChatResponse.ts`（unbounded while，每轮重建 system+tools → pre-API compaction → stream → dispatch → post-tool → auto-compaction）；`handleToolCalls` 先顺序查权限再 `Promise.all` 并发，被拒/失败/中断也配对 tool result；无全局 step cap；`SAFETY_BUFFER=100`。工具 Read/Write/Edit/MultiEdit/Bash/Fetch/Search/subagent/skills；`edit.ts` 需先 read（`readFilesSet`）+ realpath + 唯一 exact `old_string`；Read 100k chars/5k 行；Bash 50k chars/1k 行（按并行数除）、2 min 超时、5 后台 job；permissions.yaml allow/ask/exclude first-match；规则只读 cwd 第一个 AGENTS/CLAUDE/CODEX；compaction 触发 `contextLimit − maxTokens − min(max(maxTokens,0.2×…),15000)`；sessions JSON `~/.continue/sessions`；MCP `MCPManagerSingleton`；Hub/login/telemetry 移除。
借鉴：permission-then-parallel+paired results→D5/D13；permissionChecker→D6；truncateOutput→D12；loadCodebaseRules/createRuleBlock→D6/D8；compaction→D1。坑：无 global budget；plan 仍允许 Bash；头截断漏尾部错误；只读第一个 agent 文件。

**gptme**：活跃 v0.39.0；`gptme/chat.py::_process_message_conversation` 直到无可运行工具/中断/可选 `GPTME_MAX_STEPS`；`step()` → `prepare_messages` + `_reply_with_overflow_recovery`；native 或 markdown/XML 工具格式；`execute_msg` 按序执行并配对结果；retry 自管（11 次、1s 指数、60s cap、Retry-After）。`ToolSpec` 模块发现；工具含 shell/python/patch/hashline_edit/save/browser/computer/subagent/MCP；`patch.py` 用冲突标记（`<<<<<<< ORIGINAL / ======= / >>>>>>> UPDATED`）多 hunk 精确匹配、CRLF 归一、拒相对路径逃逸；shell 截断 2k pre/8k post tokens（stderr 2k/2k）+ 32 MiB byte cap；prompts 发现 AGENTS/CLAUDE/COPILOT.md；lessons Markdown frontmatter 索引；hooks（step/turn/tool/file/session/generation）；memory 分层+index；autocompact 90% 警告→70% 修剪、≥10% 收益、保护首两条、LLM 摘要 fallback；`guards` 解析 shell allow/ask/deny + secret 路径；`sandbox.py` firejail/bwrap/Docker/wasmtime 默认 none；JSONL logmanager；Flask/SSE API、ACP、Textual TUI、Tauri。
借鉴：patch.py→D2/D5；autocompact decision→D1；shell 截断→D12；guards→D6/D7；retry_policy→D3；lessons/memory→D8。坑：默认 sandbox off；env 面大；可变 hooks 扩信任面；step 上限可选。

**mistral-vibe**：全量已含 `vibe/`（`vibe/cli-rust` Ratatui TUI `vibe-rs` 3.2.9、`app_server`、`acp`、`cli`）+ `harness/core` crate `mistralai-unified-harness` 0.1.0（私有 unpublished）。Core 纯 reducer：`HarnessInput{input_id,determinism{time_unix_ms,random_seed},command}` + `HarnessCommand`（UserMessage/AgentMessage/ContextMessage/InstructionsUpsert/Compact/Reconfigure/CompletionSucceeded|Failed/HookCompleted|Failed/ToolSucceeded|Failed/FilesystemSucceeded|Failed/ApprovalCompleted|Failed/Interrupt/FailTurn）；`apply()` 返回 transition 或显式拒绝（QueueFull/StaleInput/OutOfOrderInput/InputConflict/InvalidState/InvalidCorrelation）；`HarnessState`：TurnState Idle/Active/Compacting/PostCompaction/Terminal + ActivePhase；`CheckpointV1`（deny_unknown_fields，含 pending turn/tool batch/usage/estimate correction/pending input）；大输出 10k spill、25k inline 顶；`run_typescript`(Deno)；`EstimateCorrection = max(1, reported_input/estimate)` 溢出后 ×4/3；`PermissionPolicy{default,rules}` 参数 glob + `GrantKey` 哈希。
**纠正**：代码树内没有 OS 沙箱实现——core 只发 Approval，sandbox 是 host 注入的 `SandboxAdapter` 协议，本地可 none；`vibe/cli-rust` 是 Rust TUI。
借鉴：step_protocol→D3/D5；checkpoint v1→D1；overflow correction/model_input_budget→D10/D1；permissions policy/grant_key→D6；large_output→D12；app_server/RPC→D13。不抄：Deno、PyO3/napi、capability catalog、hooks 全家桶、双 TUI/app-server；crate 私有不可直接依赖。

### 21.4 zcode / deepagents / openhands-sdk / reasonix / bionic-gpt / zoo-code / openhands(UI)

**zcode**（旧「仅根文档/契约」作废）：两级 TS monorepo（host 23 包 + 2 apps；`apps/zcode-cli` 嵌套 35 包 turbo）。真 loop 在 `apps/zcode-cli/packages/core/src/runtime/methods/turn-loop.ts`（`runRegularTurnLoop`）+ `agent/turn-machine.ts`；`packages/server` = Hono HTTP+WS host（`@zcode/rpc` ChannelServer）；`services/zcodeAgentProcessManager.ts` spawn 子 CLI JSON-RPC；`zcode-server-cli` 真 supervisor（crash budget/release/update/IPC）；`session-control` 仍 contract/facade，真实 fork 在 `core/.../session-fork.ts` + `session-fork-commit/`（预分配子身份、原子 `commitForkBundle`、权限门）；transcript 物化 `packages/bootstrap/src/zcode-protocol-v4/materialization/`。追加：append-only turn entries、microcompact（清旧 tool results 保 5 最近，ratio 0.9）、auto-compact 阈值 = effective window − 13k buffer、output reserve 8%（min 21k）、rapid-refill 熔断、repetition guard；**Skill 目录 append-only fingerprint delta**（只公告新增/变更，删除静默→前缀稳定）；ToolSearch 从 canonical history 派生（off|auto|local|native，默认 off；local per-request 投影不改历史）；权限 `deny>ask>allow>fallback` + plan read-only + guarded/yolo + session grants + Bash 解析；7 hook 事件；**无 OS 沙箱**。
借鉴：skills/listing→D18/D6；compact/policy+microcompact→D1/D3；session-fork-commit→D13/D21；permission/service→D24/D6；tool/search→D18/D12；server-cli runtime→D13。不抄：contract-only 当 runtime、desktop/UI/plugin 面积、nested monorepo。

**deepagents（修正）**：middleware 顺序：Base = Filesystem → SubAgent(inline) → Summarization → PatchToolCalls → AsyncSubAgent → user middleware；Tail = profile extra → Skills → ToolSearch → prompt caching → Memory → HITL → UnsupportedContent → ModelRefusal → ToolExclusion。Summarization：有 `max_input_tokens` 用 0.85/0.10，否则 170000 tokens/最近 6 条；先 `truncate_args_settings` 裁旧 tool 参数再摘要；被逐历史写 `/conversation_history/{session}.md`；`compact_conversation` 可 agent 调用；溢出 fallback 裁尾。`tool_token_limit_before_evict=20000` → `/large_tool_results/{tool_call_id}` 头尾预览。`BackendProtocol`：state/fs/store/composite/local-shell/sandbox/LangSmith/context-hub。`FilesystemPermission` first-match allow|deny|interrupt，interrupt 编译为 HITL `when`（bulk grep/glob/ls 保守触发）；仍工具层，shell 可绕过。fork 子代理保留父 system prompt 字节一致；dcode 已非「裸 CLI+SQLite」：hooks engine/trust、ACP、extensions、goals/rubric、sandbox registry、YOLO 确认、SQLite/LangGraph checkpoint、35k 行 app.py、Textual TUI + `langgraph dev` 子进程 + RemoteGraph SSE（双进程）。
借鉴：graph 顺序/缓存尾→D1/D13；0.85/0.10+history offload→D1/D12；_fs_interrupt→D24；fork→D13/D21；approval_mode+hooks trust→D6/D24；sandbox registry→D24。坑：LangGraph 绑定、shell 绕过、RPC 重、两套摘要阈值、bulk interrupt 过提示。

**openhands-sdk（追加）**：事件日志 = 每事件一文件 + `parent_id` 树（walk_back/path_to_root）+ 锁/长度标记/丢失占位/断尾恢复；`LocalConversation.fork`；`View` 折叠 Condensation tombstone 并强制四性质（tool-loop/batch atomicity、tool-call matching、observation uniqueness）`enforce_properties`；Condensers：`max_size=240`、`keep_first=2`、`minimum_progress=0.1`、摘要前半保留后半、硬失败 context reset 5 次×0.8；状态机 8 态（IDLE/RUNNING/PAUSED/WAITING_FOR_CONFIRMATION/FINISHED/ERROR/STUCK/DELETING）+ 近似完整转移表；500 iter/run、cost budget、`StuckDetector`（20 events；4 action-observation、3 action-error、3 monologue、6 alternating、context-window loop）；`FIFOLock` 线程键不序列化同 loop 协程（坑）；`ResourceLockManager`；STOP hook 可否决 FINISHED 并注入 `[Stop hook feedback]`；hooks 6 事件；Workspace local/remote/Docker/Apptainer/Cloud/AgentSandbox；agent-server FastAPI 大（conversations/events/bash/git/files/skills/subagents/plugins/marketplaces/workspaces/projects/profiles/hooks/MCP/auth/canvas + WS `/session/{id}` + REST batch）；`RemoteConversation`。
借鉴：事件树+View→D1/D21；Condensation→D1；状态表+锁+stuck→D3/D13；Stop veto→D14/D19；workspace trait→D7/D24/D13；6 hooks→D6。坑：4.5k 行 conversation/2.3k 行 client、FIFOLock 线程键、硬编码 stuck 阈值、Pydantic/LiteLLM 耦合、condensation 破缓存。

**reasonix（修正/追加）**：Go 2.x 很大（frontend 1157 文件/contract 663/runtime 651/ext 645/state 569/platform 562/session 487/assembly 474）。cache-first 不是某个类型，而是结构约束：`internal/assembly/boot/prompt.go` 一次性组装有序前缀；append-only 直到唯一压缩边界（`runtime/agent/compact.go`：ratio 0.90、接受上限 0.50、refold tail 32–96k、summary tag）；extension snapshot 带 `CacheHash`（system+tools）。Planner/executor：`runtime/coordinator/coordinator.go` 分会话；planner 只读 + `use_capability` + 必须 `submit_plan`/`conclude_no_changes`；`ResetPlannerSession`。修复：`internal/contract/provider/tool_args.go::closeTruncatedJSON`。Previewer/checkpoints：`contract/tool/tool.go` + `state/checkpoint/checkpoint.go` + `frontend/serve/rewind.go`（code/conversation/both）。权限 `deny>ask>allow>fallback`（composite bash 任一段 deny 即 deny）；sandbox：Linux bubblewrap/macOS sandbox-exec/**Windows 关闭** + egress bridge + git 元数据保护。13 hook 事件（仅 PreToolUse/UserPromptSubmit 阻断）；`RuntimeSnapshot` 不可变 + Extension Protocol v2 全信任 sidecar。委派 `runtime/delegation`（durable child/fleets/capability grants）、`runtime/goaleval`（无工具无历史 goal reviewer）、worktrees `platform/worktree`、remote SSH/WSL/SFTP `platform/remote`、schedrun 子进程 kill。**`workers/` 是 Cloudflare Workers 不是 agent 队列**（进程内队列是 `state/sessioninbox`+session-control）；无独立 team（`state/workgroup` 只是轨迹分组）。
借鉴：compact/projection→D1/D16；tool_args→D5/D17；checkpoint+Previewer+rewind→D22/D1；permission+sandbox→D24/D6；RuntimeSnapshot+hooks→D18/D24；coordinator→D4/D13；schedrun/inbox/worktree→D13/D20；goaleval→D2/D14/D19；delegation grants→D7/D21。坑：面大、配置边界漂移、Windows 无沙箱、checkpoint 漏 shell 外部改动、full-trust sidecar、上游停维护。

**bionic-gpt**：企业 Rust 平台非终端 coding harness：`crates/agent-harness`（Axum SSE chat，rig）、`tool-runtime`（工具/VFS/connectors）、`sandbox`（contract + `bashkit` 进程内 Bashkit 解释器，非真隔离；30 s 超时、1000 命令、2 MiB stdout、512 KiB stderr）、`builtin-skills`、`rag-engine`、`db`（Postgres/pgvector/RLS）、`web-server`（Dioxus/OIDC/SSO）、`cli-gateway`、`cron`。loop：`chat_request.rs::create_request` → `context_builder.rs`（JSON bytes/4 预算，newest-first pop；存在丢最新过大 unit、超预算仍插 system 的缺陷）→ `ui_chat_orchestrator` 流式 → `result_sink.rs::save_results_db`：在同一 DB 事务里顺序执行工具并写 Tool 行，下一 turn 由 UI/cron 触发；无 server-owned loop/cancel。工具 `run_bash/read_file/write_file/edit_file/run_python` + MCP-app；无 memory；skills SKILL.md + VFS 渐进。
坑：tool 结果全标 `run_bash`（丢真实工具名）D5；长事务包工具执行 D13；`moderation.rs::strip_tool_data` 审前剥工具内容 D7；cron 先推进 `next_run_at` 再执行，失败丢触发 D13/D17；bashkit 不是安全隔离 D7。
借鉴：sandbox contract + 结构化结果→D5/D17；`cap_stdout` 24 KiB inline + spill + 4 KiB preview→D12/D1；malformed tool call 变可重试 tool 行→D17；SKILL.md+VFS→D8；connector_network（凭据沙箱外注入+SSRF 检查）→D7。

**zoo-code（修正）**：不再是单工具一 turn——native-only tool calls + 支持并行（`parallelToolCalls: true`），但 `presentAssistantMessage.ts` 用 `DispatchState/pendingWork` 串行化展示、等 assistant message 持久化、结果连续+ID 校验；`effective-tool-policy.ts` 每请求冻结 `RequestPolicySnapshot`；工具 20+；模式 architect（只读+md 编辑+mcp）/code/debug/ask/orchestrator；`auto-approval` approve/ask/deny/timeout + DCG；layered longest-prefix allow/deny + `shared/parse-command` 拆链 + `containsDangerousSubstitution`；`ShadowCheckpointService` shadow git + `recordedCheckpoint` 只接受记录的 hash + restore `git clean -fd`/`reset --hard`；condense **fresh-start**（旧消息全打 `condenseParent` + 一条摘要 user 消息 + 折叠文件上下文）；truncation 打 `truncationParent` 偶数条 + marker，`getEffectiveApiHistory` 仅当摘要/marker 仍存在才过滤（rewind-safe）；**无 hooks/plugins**；`new_task` 校验+待办+审批再 `delegateParentAndOpenChild`。`docs/architecture/task-lifecycle-gap-report.md` 实证 race。
借鉴：DispatchState→D13；non-destructive tags→D1/D12；apply-patch partial failure→D5/D17；auto-approval→D6/D7（替换 regex 为 AST）；shadow-git→D1/D22；dual timeout→D12/D13。坑：6.7k 行 Task + 4.6k 行 ClineProvider、11 个状态 owner、前缀 allowlist 可被 alias/hook 绕过、condense 丢证据。

**openhands(UI)（追加）**：`@openhands/agent-canvas` React UI；WS frames：`sync{from_seq,through_seq}` / `durable{seq,event}` / `transient` / `item_started` / `delta` / `item_aborted` / `error`；`session-seq-cursor.ts` 用**最高连续 seq**（非 max，durable 乱序到达），超 1024 帧 gap 会跨过；重连 `after_seq` + `sync` 边界 + event-id 去重抑制副作用；streaming delta 按 item_id 由 durable 事件退休；`CondensationEvent{forgotten_event_ids,summary,summary_offset}`；workspace 模式 local_repo/new_worktree/docker_container；hooks `.openhands/hooks.json`（5 s 超时，local only）；client tools 经 `postClientToolResult` 作带前缀 user 消息、localStorage 账本防重放（跨 tab RMW 不安全）；transcript export 严格分页+计数校验。坑：event store/export 按 timestamp 排序而非 seq；`/goal` 时 client-tool 结果静默丢弃；1024 gap 跳过；cloud resume hole；count/search 非原子。借鉴：durable/transient envelope→D13/D17；连续 cursor→D13；replay 副作用抑制→D13/D1；condensation event→D1；hooks config→D6/D7。

### 21.5 openclaw / hermes-agent 全量审计

**openclaw**（全量已含，HEAD 9deb3f787，非稀疏，MIT）：**状态与规模**：TS monorepo（pnpm，`package.json` v2026.12.19，SQLite schema `state:42 / agent:48`）。70,512 跟踪文件 / ~16.98M 行；TS 家族 59,385 文件（测试 25,467 个），非测试 6.49M 行 + 测试 7.25M 行。`src/` 7.41M 行（非测试 TS 3.37M/测试 3.99M）：`src/agents` 5,932 文件（非测试 654k/测试 837k；顶层 1,166 个非测试文件）、`src/gateway` 6,195（683k/1.05M）、`src/infra` 3,598、`src/config` 2,106、`src/plugins` 1,808、`src/commands` 1,642、`src/cli` 1,472、`src/cron` 727、`src/channels` 541、`src/sessions` 257、`src/skills` 251（26.7k 行）、`src/secrets` 248、`src/node-host` 247、`src/tui` 214、`src/acp` 183、`src/process` 292（25k）、`src/security` 98（8.7k）、`src/hooks` 91、`src/audit` 59、`src/context-engine` 30（非测试 2.5k）、`src/mcp` 28、`src/plugin-sdk` 820（59k）。`extensions/` 14,002 文件 / 189 个扩展目录（非测试 TS 1.25M+测试 1.25M）：`codex` 1,209、`qa-lab` 892、`browser` 738、`knowledge` 546、`memory-core` 492、discord/telegram/slack/matrix/feishu 等通道、`policy` 57/16k、`skill-workshop` 35、`active-memory` 20、`deepseek` 12。`ui/` 8,639（Solid 控制台，非测试 TS 0.77M）；`apps/` 4,302（仓内 Swift 672k 行、Kotlin 299k 行主要在此：macOS/iOS/Android/Linux）；`scripts/` 3,393；`test/` 3,192；`qa/` 634；`docs/` 1,391。`packages/` 26 个内部包 1,664 文件：`agent-core` 79（非测试 10k 行；`embedded-agent-runner/` 顶层 97k 行、`run/` 489 文件 142k 行含 test-support）、`ai` 418（40k）、`gateway-protocol` 30.7k、`memory-host-sdk` 9.7k、`tool-call-repair` 19（4k）、`llm-core` 23（2.4k）、`normalization-core`、`retry`、`net-policy`、`terminal-core`、`markdown-core` 等；`crates/` 仅 4 个 Rust crate（76 文件/17.1k 行 rs：gateway-client、iroh-ffi、iroh-node、node-host）。入口：`openclaw.mjs`→`src/entry.ts`；CLI `src/cli`/`src/commands`（gateway/agent/onboard/doctor/security audit）；Gateway RPC `agent`/`agent.wait`；内置 runtime `src/agents/embedded-agent-runner/run-loop.ts::runPreparedEmbeddedLoop`；另有第二 runtime 插件 `extensions/codex`（697 非测试文件/155k 行，Codex app-server）、`claude-cli`/`copilot`/`muse` CLI 后端与 ACP（`src/acp`、`extensions/acpx`）。provenance：`packages/agent-core` 改编自 Pi/pi-mono，repetition-guard 改编自 Hermes（`THIRD_PARTY_NOTICES.md:111-135,224-231`）。

**真 loop 路径与机制**：内核 `packages/agent-core/src/agent-loop.ts`：`runAgentLoop`(:84)→`runLoop`(:138)，宿主 `run-loop.ts:76` 外层 `runRetryBudget` 循环包 `prepareAndDispatchEmbeddedRunAttempt`。内核无 max-iteration，`while(true)` 由 `hasMoreToolCalls` 决定（:329-334：`continuationRequired || (stopReason==="stop" && endTurn===false) || (executedToolBatch && !terminate)`）；退出靠 `shouldStopAfterTurn`/`prepareNextTurn`/abort/`getFollowUpMessages`。宿主只设重试预算 `resolveMaxRunRetryIterations`（24+8×auth profile，clamp 32–160，`run/helpers.ts:49-60`），模型成功一次即重置（`run/retry-budget.ts:24-26`），progress continuation 返还一次。流式工具：`agent-stream-response.ts:474-496` 在 `toolcall_end` 且 `async:true` 时立刻提交 message 片段并 `enqueueTools`，与模型流并行；工具表有 `sessions_yield` 才开启 `asyncToolExecution`（:325）。默认并行；有 `executionMode:"sequential"`/`config.toolExecution`/待处理 steering 时转串行（agent-loop.ts:500-520）；`executeToolCallGroups` 分段派发、段间查 steering（:551-679），被跳过的调用也补配对 tool result（`completeUnstartedToolCall`）。流中 steering 只接受不破坏前缀的 user 消息（`stream-steering.ts:85-98`；`agent-stream-response.ts:235-242` 先 `JSON.stringify` 比对前缀）。中断：`ToolInterruptions`（`tool-interruption.ts:45-147`）只打断 `interruptible` 工具并支持 hold，`agents_wait`/`process poll` 视为 wait（:26-31）；abort 生成失败 assistant 消息并 `appendInterruptedTurnMessage`（:157-185,350-359）。守卫：`tool-repeat-guard.ts:7-8,86-95`（同工具同参连续 3 次 note、20 次停；`repeatable` 豁免，跨可重复性变化另计 exact 连击）；assistant 重复输出 `repetition-guard.ts`（首检 16k/尾窗 64k/60 字符窗/≥5 重复，Hermes 来源）+工具参数退化空白 1024 字符（agent-stream-response.ts:414-445）；插件 `before_agent_finalize` 可要求再跑一轮或强制 finalize（docs/plugins/hooks/prompt-and-session.md:309-320）。重试与升级：`run/failover-retry-controller.ts`（`MAX_TRANSIENT_RETRIES=8` :36、`MAX_RATE_LIMIT_ATTEMPTS=16` :94、0.5–1.5 抖动 :87、provider Retry-After ≤ `retry.provider.maxRetryDelayMs` 60s），错误分类 `src/agents/failover/`（classify、context-overflow 表、retry-evidence），决策 `run/failover-policy.ts:97-206`：同模型重试→轮换 auth profile→fallback model，billing/auth/refusal 不重试；有 fallback 时用掉一半 run timeout 即停同模型重试（docs/concepts/retry.md）；静默/断流/输出上限后从已存 transcript 续跑，已完成工具不重放、未完成不执行并提示查证。坏调用：`run/attempt.tool-call-argument-repair.ts`（64k 缓冲，修 smart quotes/已知 key/括号）+ `packages/tool-call-repair`（把 `<function=…>`/`[tool:…]` 纯文本伪调用提升为结构化，保护代码区）+ `packages/ai/src/transports/openai-completions-dsml.ts`/`deepseek-dsml-grammar.ts`（DeepSeek DSML 文本调用恢复，256k 缓冲）。响应整形：空回复再问一次、`NO_REPLY` 静默、改完文件未跑命令提醒（docs/concepts/agent-loop.md:119-139）。

**上下文/缓存/压缩/记忆**：system prompt 由 host 生成（`src/agents/system-prompt.ts`，760 行；stable/dynamic/runtime 区 + `TURN_ENVIRONMENT_SECTIONS` :224-232、稳定前缀 LRU :116-133），`<!-- OPENCLAW_CACHE_BOUNDARY -->`/relocatable 边界 `packages/ai/src/utils/system-prompt-cache-boundary.ts:5-8`；日期/时区/后台任务放每轮 runtime context 不进 system（docs/concepts/system-prompt.md）；bootstrap AGENTS/SOUL/IDENTITY/USER/BOOTSTRAP/MEMORY 20,000 字符/文件、60,000 合计（`bootstrap-budget.ts`），子代理只拿 AGENTS.md。工具表面首轮按 `name` 排序后冻结（`session-prompt-state.ts:725-727`；MCP 目录按 server+toolName，`agent-bundle-mcp-names.ts:12-18`），后续只拒调用不摘工具；仅 `/new`、压缩、换模型/路由/工具模式重建（docs/reference/prompt-caching.md:33-42），`agent-tools.prefix-stability.test.ts`+`OPENCLAW_PROMPT_CACHE_ASSERT` 守前缀，`prompt-cache-observability.ts` 报「prefix changed within session outside a rebuild point」。缓存旋钮：`cacheRetention short|long|none`、`promptCacheTtl 30m|12h`（`extra-params.ts:311-313`）、`cachePrewarm`（`attempt-history-prepare.ts:327`）；Anthropic ≤4 断点（last tool、session 共享 system 块、最后 2 条 user，`anthropic-payload-policy.ts:272-354`）；自动压缩摘要作为会话下一正常请求复用缓存；idle keep-warm（`prompt-cache-keep-warm.ts:128-136`：≥50k prompt、ping "." ≤16 token、≤12h、成本达重写一半停）与 idle summary（≥150k，`prompt-cache-idle-compaction.ts:19`，缓存过期才应用）。上下文引擎 `src/context-engine/types.ts:43-50,252-356`（bootstrap/maintain/ingest/afterTurn/commitTurn/assemble/compact/prepareSubagentSpawn/onSubagentEnded，能力声明+quarantine 回落默认引擎 `registry-quarantine.ts`）；默认 `legacy`。压缩：默认 `reserveTokens=16384`、`keepRecentTokens=20000`（`sessions/settings-manager.ts:131-140`），reserve 钳到 ≤25% ctx（`agent-compaction-constants.ts:1-12`），阈值 `min(ctx−reserve, 0.85×ctx)`（`packages/ai/src/utils/compaction-threshold.ts:1-13`）；触发=请求前（`run/request-boundary-compaction.ts`）、历史守卫 80%×16 MiB/10,000 条=12.8 MiB/8,000（`run/session-context-limits.ts:4,19`、`sessions/session-manager-core.ts:753-755`）、溢出后压一次重试一次（`run/overflow-context-recovery.ts:207-416`，重放不安全走 `retryFromTranscript`）、`/compact`、idle summary；摘要前 silent memory flush。checkpoint 9 段（`sessions/compaction/checkpoint.ts:62-75`：Goal/Pending asks/In progress/Next/Done/Decisions/Constraints/Exact identifiers/Unverified），6,000 token、原地更新、`[m:<n>]` 引用、quotes ≤16,000（:107）；token 估算 provider usage 锚定+尾估（`compaction-preparation.ts:65-70,127-172`），CJK-aware `estimateStringChars` + 图片 2,000（`compaction-cut-point.ts:29,95-97`）。`packages/agent-core/src/harness/compaction/*` 另有一套同参 compaction（`compaction.ts:36-40`）。会话：entry 树 `id/parentId` + `supersedesEntryId`，SQLite `openclaw-agent.sqlite`（docs/reference/session-management-compaction/store.md；schema.md:78-96）；`sessions.rewind` 只回退对话、不回滚文件（docs/web/control-ui/chat.md:436）。记忆：`extensions/memory-core`+`memory-host-sdk`：MEMORY.md/USER.md + `memory/YYYY-MM-DD.md`，provenance（owner/agent/untrusted/system；网络结果后该轮写入记 untrusted），trigger/importance、project tag、standing intents（≤3 次/24h/90d）、`memory_search/memory_get` 混合检索（SQLite FTS/vector，可换 Postgres）、写入前 memory flush（docs/concepts/memory-architecture.md）。

**工具与分发/权限/沙箱**：策略=profile（minimal/coding/messaging/full）+allow/deny+group:fs/runtime/web/sessions/…（docs/gateway/config-tools/tool-policy.md，`bash`→`exec` 别名）；工具约 40 个：`exec/process/terminal/code_execution`、`read/write/edit/apply_patch/ls`、`web_search/web_fetch/x_search`、`browser`、`sessions_*`、`subagents`、`agents_wait/agents_list`、`message`、`memory_*`、`skills_search/skills_read`、`skill_workshop`、`automations`、`gateway/nodes/plugins/openclaw`、`ask_user`、`secrets`、`goal_*`、`progress_card`、`image/video/music_generate`、`tts`、`pdf`、`computer`、`screen/theme`、`transcripts`（`src/agents/tools/` 241 模块、`openclaw-tools.ts`）；默认开 Tool Search（`tools` 模式：18,000 字符目录+MCP 目录+`tool_search/tool_describe/dispatch_action`，docs/tools/tool-search.md）与可选 Code Mode（`exec`/`wait` JS，Node 执行器非安全边界，可选 QuickJS；`src/agents/code-mode*.ts`）。契约 `AgentTool`：`executionMode/interruptible/repeatable/async/prepareArguments`（`agent-core/src/types.ts:232-250`）；`before_tool_call` 改参/阻断/要审批，`after_tool_call` 观察，`tool_result_persist`/`before_message_write` 同步改或阻止（docs/plugins/hooks/reference.md）。输出：单结果 ≤{16k,32k,64k} 字符（<100k/≥100k/≥200k ctx，且 ≤30% ctx；`tool-result-limits.ts:5-10`），头 70%/尾 30% + 省略提示（`tool-result-truncation.ts:380`），全文落盘（`Full output: <path>`），聚合上限 50% ctx、超单结果 4 倍 elide（:42-43）；cache-ttl 剪枝默认关、Anthropic 智能开：<30% ctx 不剪、>4,000 字符保首尾 1,500、≥50% ctx 且可剪 ≥50,000 字符整条占位、只剪旧工具结果（docs/concepts/session-pruning.md；`tool-result-truncation.ts:247,279-281`）。文件工具：`read` 2000 行/50KB+offset/limit/cursor（`harness/utils/truncate.ts:1-2`、`sessions/tools/read.ts:451-455`）；`edit` 精确唯一匹配+fuzzy 归一化兜底仍须唯一+重叠报错（`edit-diff.ts:463-545`）+写后 `verifyPersistedUtf8File`；`write` 预读旧内容+持久化校验（`write.ts`）；`apply_patch` 多文件 Begin/End Patch、Add/Delete/Update/Move、`@@` 上下文唯一、行模糊兜底（`apply-patch-parse.ts`、`apply-patch-update.ts`）；**无 read-before-edit 账本**。Shell：`exec` 默认 1800s（`exec-tool-timeout.ts:8-10`）、`yieldMs=10,000` 转后台、`background:true` 服务由 `process` 管（list/poll/log/write/send-keys/submit/paste/kill/clear，`bash-tools.process-schema.ts`）；后台结束起新 turn 带 exit code/时长/末 2,000 字符+全文路径（≤64 MiB）；`kill-tree.ts` Unix 进程组/PTY session、Windows `taskkill /T`、SIGTERM→SIGKILL；拒控制字符、>131,072 字符、>2 层 shell wrapper、不可解析命令（docs/tools/exec.md:170-177）。权限：多层工具策略 pipeline（`effective-tool-policy.ts`、`conversation-tool-policy-pipeline.ts`、`tool-policy.ts`）+沙箱工具表二次过滤；`tools.exec.mode` 五档 deny/allowlist/ask/auto/full（host 默认 full）；审批文件 `src/infra/exec-approvals*.ts`（`askFallback` 默认 deny；allowlist `argPattern`；链 `&&/||/;` 全段通过；重定向/`$()`/`NAME=value`/算术循环不可分析即拒；`allow-always` 仅解包 env/flock/nice/nohup/stdbuf/timeout；safeBins 默认 cut/uniq/head/tail/tr/wc 仅 stdin；`strictInlineEval` 覆盖 python -c/node -e/git -c/awk/sed/xargs；`auto` 由 reviewer 模型 30s 超时转人，只给命令与环境变量名；审批与工具策略取严，docs/tools/exec-approvals.md:16-25,331-409、docs/tools/exec.md:228-268）。沙箱 `src/agents/sandbox`（174 文件）：docker/podman/ssh/openshell/crabbox（`config-contract.ts:6`）；默认 `mode=off`、scope=agent、workspaceAccess=none（ro 关 write/edit/apply_patch）；容器默认 `readOnlyRoot:true`、`network:"none"`、`capDrop:["ALL"]`、no-new-privileges（docs/gateway/sandboxing/docker-backend.md:37-38）。

**安全（taint/信封/审批）**：信任模型先声界：一 Gateway=一信任域，不隔离互不信任者；能写 `~/.openclaw` 即 operator（docs/gateway/security/trust-model.md:10-30）。Gateway auth 默认强制（含 loopback）：token/password/trusted-proxy、`connect.challenge` nonce 签名、device token+设备/节点配对审批（本地免审、SSH 验证自动）、非 loopback 无 auth 拒启、rate-limit；operator scopes/roles（docs/gateway/operator-scopes.md、docs/gateway/security/network-exposure.md:80-100）；HTTP 默认工具 deny 表（`src/security/dangerous-tools.ts:4-26`）；DM 默认 `pairing`（8 位码/1h/每账号挂起 ≤3，docs/channels/pairing.md）。外部内容信封：`src/security/external-content.ts:304-335` 随机 16hex id 包 `<<<EXTERNAL_UNTRUSTED_CONTENT id=…>>>`+warning+Source/From/Subject+`---`；`replaceMarkers` 先折叠全角/零宽/别名再重写伪造边界（:161-227），`sanitizeModelSpecialTokens` 去 40+ 特殊 token（含 DeepSeek `<｜User｜>`，:40-101），JSON 内转义（:237-242）；web_search/web_fetch/邮件/hook payload/下载文件包，发件人附件不包；`wrapPromptDataBlock` 把 `<`/`>`/`<!--` 实体化（`src/agents/sanitize-for-prompt.ts:19-96`）；`allowUnsafeExternalContent` 默认关；`before_model_request` 插件可改写/拦截最终请求（10s，失败不发，禁改 tools/model/access）。taint：`packages/agent-core/src/turn-taint.ts`（`resultContentSource:"network"` 或未解析 memory recall→turn tainted，跨轮 `isActiveTurnTainted`）+宿主 `turn-taint-state.ts`；用途：`dangerous-tools.ts:99-108` 在 `turnTainted && senderIsOwner!==true` 时撤 owner 级工具（gateway/plugins/nodes/sessions/terminal/portal…），插件 hooks 得 `ctx.turnTainted`，记忆 provenance 记 untrusted，子代理结果透传。密钥：SecretRef（env/file/exec/store）+SQLite secret store，模型凭据出口占位符 `oc-sent-v2.…` 发送前替换、未知占位符阻断、日志脱敏（docs/gateway/secrets/runtime-model.md）；`openclaw secrets audit --check`。审计：`src/security/audit*.ts` 几十类 checkId（fs 权限/auth/暴露/sandbox/hooks/browser/插件与技能 `--deep` 代码扫描；`--fix` 修部分，docs/gateway/security/audit-checks.md）；`security.installPolicy` 外部命令评估插件/技能安装（`install-policy.ts`）；ClawHub 归档校验+skills scanner（`src/skills/scanner.ts`）。`src/audit` 为执行决策/审计收据。

**子代理/技能/MCP/hooks/插件/其他**：子代理：`sessions_spawn`（`isolated` 默认 / `fork` 复制 branch，>100k token 自动降 isolated，docs/reference/session-management-compaction/schema.md:35）+`sessions_yield`+`subagents`+`agents_wait`；`src/agents/subagents/{spawn,registry,announce,completion,swarm}`；默认并发 8/会话、活跃子 5、深度 5（`src/config/agent-limits.ts:19-22`），swarm 32/50/200；`runTimeoutSeconds` 默认 0（无超时）；隐藏子移除 gateway/openclaw/message/sessions_send/…，到深度上限再去 spawn/list/history/search；子用 agent id 凭据、不继承父所选账户；memory audience 带 lineage 校验；隐藏子结束时杀其后台服务；重启：graceful 续跑、crash 不恢复只投递既有答案或中断通知（docs/tools/subagents/operations.md）。技能：`src/skills`：7 级来源优先（workspace/skills→.agents/skills→~/.agents/skills→state/skills→workshop→bundled→extraDirs/plugin）、`metadata.openclaw` gating、`disable-model-invocation`、prompt 预算 18,000 字符（`skill-prompt-limits.ts:11`）、`skills_search/skills_read`（256 KiB、拒 symlink/越界）、ClawHub 安装/扫描、`skill_workshop` 自学习（auto 默认：每 10 次模型调用后 idle 30s 审阅，同 provider/model/auth、仅 `skill_workshop`、至多改一技能、可 undo、30 天未用归档、skill diet；docs/tools/self-learning.md）。MCP：`mcp.servers`（stdio/SSE/Streamable HTTP），`<safe-server>__<safe-tool>`；会话级 runtime（`agent-bundle-mcp-*`：惰性 stdio、catalog、启动退避/cooldown、OAuth 失败隐藏、session disposal、tool filter）；说明前 2,000 字符入 prompt；`openclaw mcp serve` 反向暴露；同工具策略。hooks：插件 hooks 30+ 事件（before_model_resolve/prompt_build/agent_run/model_request/agent_reply/agent_finalize、llm_input/output、before/after_tool_call、tool_result_persist、before_message_write、channel ingress、message_*、session_*、before/after_compaction、before_install、gateway_*/cron_*；docs/plugins/hooks/reference.md：matcher/priority/timeoutMs、gate 型阻断、observe 型记录继续）；内部 hooks=`HOOK.md`+handler（bundled boot-md/bootstrap-extra-files/command-logger/compaction-notifier/session-memory/gmail watcher，**无 timeout/retry/优先级**，docs/automation/hooks.md:112-123）。插件：189 扩展目录；manifest+SDK 分级（`src/plugin-sdk` 59k 行），可注册 provider/channel/tool/hook/service/CLI/context engine；ClawHub/npm/git/local/marketplace 安装+`security.installPolicy`。其余（不做）：~20 通道（discord/telegram/slack/whatsapp/signal/imessage/matrix/feishu/msteams/line/irc/nostr/tlon/zalo…）、Solid 控制台 `ui/`、companion apps、node-host/设备、语音通话/会议 bot、媒体生成（image/video/music/tts）、browser/cua、cron 727 文件、workboard/logbook/team-reports、knowledge/memory-wiki、云 worker（openshell/crabbox）、ACPX；`extensions/qa-lab` 892 文件/103k 非测试行 + `qa/` 场景 YAML（mock-openai、taxonomy 成熟度、perf pack、personal-agent 10 场景、agentic-parity）。测试：vitest 项目矩阵（`test/vitest/vitest.config.ts`），`pnpm check` 含 import-cycles/架构/db-first/provider-branching-ratchet/AGENTS.md 大小等大量 ratchet。

**provider/缓存**：`packages/ai`（418/40k）+`packages/llm-core`+provider 插件（anthropic/openai/google/deepseek/kimi/moonshot/minimax/zai/xai/ollama/vllm/openrouter/cloudflare/bedrock/vertex…）；API：anthropic-messages、openai-completions、openai-responses（chatgpt-responses/websocket/continuation）、google、mistral；传输层按 transport 分 `payload-policy`。缓存：`providers/cache-retention.ts`；Anthropic 4 断点+5m/1h+server-side `clear_tool_uses_20250919`（trigger max(50k, 0.3×ctx)、keep 3、clear_at_least max(12.5k, 0.05×ctx)，docs/concepts/session-pruning.md）；OpenAI `prompt_cache_key`+12h lifetime；Google 显式 cache 句柄（`google-prompt-cache.ts`）；自定义端点 `compat.cacheControlFormat:"anthropic"`；`compat.supportsPromptCacheKey/supportsLongCacheRetention`。reasoning 回放：`anthropic-thinking-replay.ts`、`openai-completions-reasoning-replay.ts`（thinkingFormat openai/openrouter/deepseek/together/zai；`reasoning_content` 回放名单含 DeepSeek V4/Kimi/MiMo，400 拒执即自动删字段并记忆 `rejectedReasoningEchoes`）、`openai-request-reasoning.ts`。DeepSeek：`extensions/deepseek/stream.ts`（V4 thinking wrapper：minimal/low→low、max→max、其余 high）、`models.ts`（flash/v4-pro 1M ctx/384k out）、`extra-params.ts:478-539` 对非原生兼容端点剥离 `thinking` 与历史 `reasoning_content`、`deepseek-dsml-*`+`openai-completions-dsml.ts` 解析/过滤 DSML；`llm-idle-timeout.ts:39-42`（云 120s、自托管 300s、首事件 120/300s）；GLM/MiniMax/MiMo/Google 各有 thinking wrapper（`extra-params.ts:693-708`），provider 特例多。

**借鉴（→D）**：`external-content.ts` 随机 id 信封+边界折叠+特殊 token 剥离+JSON 转义→D7/D5；`dangerous-tools.ts`+`turn-taint.ts`→D7/D24；`prompt-cache-observability.ts`+`system-prompt-cache-boundary.ts`+`session-prompt-state.ts`（工具冻结/前缀稳定性测试）→D6/D1/D16；`failover-policy.ts`+`failover-retry-controller.ts`+`retry-budget.ts`（进度重置/轮换/窗口/分类不重试）→D3/D17；`tool-repeat-guard.ts`+`repetition-guard.ts`+退化空白检测→D3/D19；`agent-stream-response.ts`（流中异步工具）+`stream-steering.ts`（前缀不变才注入）+`ToolInterruptions`→D13/D17；`tool-result-limits.ts`+`tool-result-truncation.ts`（16/32/64k、70/30、落盘、聚合 50%）+`contextPruning cache-ttl`→D12/D16/D1；`sessions/compaction/checkpoint.ts`（9 段、6k、[m:n]、原地改）+`compaction-threshold.ts`（min(ctx−reserve,0.85ctx)）+`overflow-context-recovery.ts`（压一次重试一次+重放安全提示）→D1/D2/D17；`memory-architecture.md` provenance（owner/agent/untrusted/system）+memory flush→D7/D8/D21；allowlist argPattern/safeBins/strictInlineEval/`exec-auto-reviewer`→D6/D24/D5；`kill-tree.ts`（进程组/`taskkill /T`）+`process` 工具→D13/D5；`security audit` `--deep --fix`+`installPolicy`→D24/D6；`skill_workshop` 后台审阅（10 次调用/30s idle/仅一工具/undo）+`skills_read` 256KiB→D8/D18；`before_agent_finalize`（revise/finalize）→D4/D14/D19；`agent-tools.prefix-stability.test.ts`+qa-lab mock-openai/agentic-parity→D14/D2。

**坑/不抄**：① 规模失控——70.5k 文件/16.98M 行（非测试 TS 6.49M+测试 7.25M，25,467 个测试文件），`src/agents` 顶层 1,166 个非测试文件、`embedded-agent-runner` 顶层 97k 行 + `run/` 489 文件 142k 行；同一功能多层转发（如 `bash-tools.ts` 仅 7 行 re-export）+多套 compaction（agent-core harness 与 host `sessions/compaction`）+多 runtime（openclaw/codex/claude-cli/copilot/muse/ACP）并存，审计须靠大量 AGENTS.md 与 ratchet 脚本；Tea 只留「一个 loop + 一层工具策略 + 一套压缩」。② 默认松：`tools.exec.mode` 在 gateway/node 默认 full（无审批）、sandbox 默认 off、`subagents.runTimeoutSeconds` 默认 0（无超时）、`fork` >100k token 静默降 isolated、rewind 不回滚文件、Code Mode Node 执行器不是安全边界、trust model 自承单 Gateway 不能隔离互不信任用户——与 D24/D3/D19 冲突，不能照搬默认值。③ 无 read-before-edit 账本：`edit`/`write`/`apply_patch` 均不检查文件是否被读过（旧版 §7.3/§9 不应据此宣称有）；write 还会整文件覆盖。④ taint 覆盖有限：owner 本人 turn 被 taint 不撤权（`senderIsOwner===true` 时 `hasGatewayOwnerToolAuthority` 仍真），无 operatorAuthority 的 denylist 未用 taint；安全靠多层拼装（approval/policy/sandbox/taint/audit/installPolicy）不在单一边界。⑤ 配置与触发面过大：compaction 有请求前 85%/历史守卫 12.8 MiB·8,000 条/溢出/空闲摘要 4 条路径 + 2 套实现；cache-ttl 剪枝默认关、Anthropic 智能开；`contextPruning`/`promptCacheKeepWarm`/`idle`/`memoryFlush` 等开关交错。⑥ provider folklore 硬化：`DEEPSEEK_V4_MODEL_IDS`、`REASONING_CONTENT_REPLAY_MODEL_IDS`（DeepSeek/Kimi/MiMo 名单）、`deepSeekV4NativeThinkingAllowedByCompat`、`MIMO_*`、`ANTHROPIC_MAGIC_STRING_TRIGGER_REFUSAL` 等模型/厂商特例散落 `extra-params.ts`、`replay` 文件、`failover-policy.ts` 正则；应表驱动。⑦ hooks 双轨+内部 hook 无 timeout/retry/优先级；插件全量代码进 Gateway 进程并有 189 个扩展面；⑧ 行为依赖 prompt/工具目录 18,000 字符预算的截断顺序；QA lab 依赖私有 CLI（`OPENCLAW_ENABLE_PRIVATE_QA_CLI=1`）。

**纠正**（相对 §7.2 openclaw 行、§7.3「OpenClaw」段、§9 openclaw 行）：
① 「稀疏（`src/agents`、`src/gateway` 缺失）」作废：HEAD 9deb3f787 全量含 `src/agents` 5,932 文件（非测试 TS 654,313 行/测试 836,801）、`src/gateway` 6,195（683,029/1,054,285）、`src/context-engine` 30、`src/plugins` 1,808；全仓 70,512 文件/16.98M 行；TS 家族 59,385 文件（25,467 测试）/非测试 6.49M 行+测试 7.25M 行；extensions 14,002（189 个扩展目录）；ui 8,639；apps 4,302；crates 4 个/17.1k 行 rs。
② §9「~591k 行」错（实际非测试 TS 6.49M 行，含测试 13.7M）；「五位数测试」对（25,467 测试文件）。
③ §7.3「工具按名/描述排序」不准确：只按名（`session-prompt-state.ts:725-727` 首轮 `name.localeCompare` 后冻结；MCP 按 server+toolName，`agent-bundle-mcp-names.ts:12-18`），无按描述排序。
④ §7.3「结构化摘要 goal/constraints/progress/decisions/next-steps」不准确：现为 9 段 checkpoint（Goal/Pending asks/In progress/Next/Done/Decisions/Constraints/Exact identifiers/Unverified），6,000 token 预算、`[m:<n>]` 引用、原地更新（`sessions/compaction/checkpoint.ts:62-75,255-276`）；sender 归属与语言指令在 `packages/agent-core/src/harness/compaction/summarization-prompts.ts:6-10`。
⑤ §7.3/§9「taint（网络来源结果剥离 owner 权限）」半对：仅 `turnTainted && senderIsOwner!==true` 撤 owner 工具权（`src/security/dangerous-tools.ts:99-108`），owner 自身 turn 被 taint 不撤；无 operatorAuthority 的 denylist 分支未读 taint。
⑥ §7.3 安全项遗漏/演进：sandbox 后端现含 docker/podman/ssh/openshell/crabbox，默认 `mode=off`、`workspaceAccess=none`、容器 readOnlyRoot+network none+capDrop ALL+no-new-privileges；新增 `openclaw security audit [--deep] [--fix]`（`src/security/audit*.ts`）、`security.installPolicy`、`tools.exec.mode` 五档（默认 host full）、safeBins/argPattern/strictInlineEval、secret 出口占位符 `oc-sent-v2.…`、trusted-proxy/device-token/`connect.challenge`。
⑦ §7.3「无核心 max-iteration」仍成立（agent-core 无上限）；宿主新增 `runRetryBudget`（24+8×profile，32–160 clamp，成功重置，`run/helpers.ts:49-60`、`run/retry-budget.ts`）——是重试预算，不是总步数上限。
⑧ §7.3「会话 entry 树」仍对，但需补：Gateway 默认 SQLite（`openclaw-agent.sqlite`，session 行+transcript 事件；`sessions.json` 仅为迁移），事件带 `supersedesEntryId`；`sessions.rewind` 只回退对话不回滚文件（docs/web/control-ui/chat.md:436）。
⑨ §7.3 工具项演进：默认开 Tool Search（18,000 字符目录+`tool_search/tool_describe/dispatch_action`）与可选 Code Mode；工具结果上限 16k/32k/64k（≤30% ctx）、头 70%/尾 30%（`tool-result-limits.ts:5-10`、`tool-result-truncation.ts:380`）、全文落盘；`exec` 默认 1800s（非 180s）、`yieldMs` 10,000 转后台、后台结束新 turn 带末 2,000 字符。
⑩ §9「多余（不抄）」仍对（多通道网关/companion apps/语音媒体/cron/多代理管理）；再加明显多余的：Codex harness 第二 runtime（`extensions/codex` 697 非测试文件/155k 行）、ACP/ACPX、cloud workers（openshell/crabbox）、workboard/logbook/team-reports、knowledge/memory-wiki RAG、QA lab 私有栈。

**hermes-agent**：全量已含（非稀疏）。**状态与规模**：Python 主力，14,641 个 `.py` / 3.56M 行（`tests/` 占 10,413 / 2.16M；非测试 ~4,228 / ~1.4M），另 TS 5,516 文件（`apps/desktop`、`ui-tui`、`web`）。重目录：`agent/` 586 py/205.6k 行（顶层 459 项）、`hermes_cli/` 1083/412.7k、`gateway/` 484/171.7k、`tools/` 303/100k、`plugins/` 314/85k、`persistence/` 191/62k、`tui_gateway/` 143/58.6k、`cron/` 72/25k、`terminal_backends/` 53/20k、`approval/` 49/13k、`evals/` 178/27.7k。入口：`hermes_cli.main:main`（`hermes`）、`agent.legacy_cli:main`、`acp_adapter.entry:main`；`cli.py`（REPL+slash）、`gateway/run.py::main`（多平台网关+`gateway/platforms/`）、`tui_gateway/`、`cron/scheduler.py`、`batch_runner.py`（JSONL 批量）、`evals/`（178 live probe）、`hermes_sdk/`。根 `AGENTS.md` 约定：单核多面、prompt cache 神圣（仅压缩可改历史）、核心工具窄腰、每文件 ≤2000 行、`scripts/check`+`scripts/boundary_lint.py`、`tests/ci/test_prompt_surface.py` 冻结 prompt/tools 快照。

**真 loop 路径与机制**：`run_agent.py` 是 `AIAgent` 门面（mixin：`agent/turn_facade.py`、`turn_facade_lease.py` 跨进程 turn lease+看门狗）；真 turn 在 `agent/conversation_loop.py::run_conversation→_run_conversation_turn`，phase 拆到 43 个 `agent/turn_*.py`（~21.5k 行）：`begin_iteration→prepare_iteration→assemble_api_request→run_preflight_gate→_run_api_retry_loop(build_api_request→perform_api_call→check_api_response; handle_api_error)→apply_retry_restarts→normalize_model_response→run_tool_round|finish_text_response`。停止：`agent/iteration_budget.py::allows_another_model_call`（线程安全 `IterationBudget`；`max_iterations` 默认 `sys.maxsize`（`run_agent.py:243`）、`max_turns` 默认 `TURN_LIMIT_UNLIMITED`，无轮数上限；`execute_code` 轮 `refund()`；超预算一次 `_budget_grace_call`）；`--run-budget` 80% 向最新 tool 行追加 wrap-up（cache-safe）；中断/steer 在 `agent/interrupt_control.py`；`agent/turn_stop_gates.py` 五门续跑：迟到 LSP 诊断（≤3）、有限后台完成、verify-on-stop、`pre_verify` hook、kanban 终态工具（候选答案留 `pending_verification_response`）。重试：`_api_max_retries=3`（`agent/agent_init.py:1251`）；`agent/retry_utils.py::jittered_backoff`（5s×2^n、cap 120s）；`turn_retry_state.py::TurnRetryState` 40+ one-shot 守卫（401/OAuth、thinking 签名、图缩…）+restart 信号；`turn_recovery_autorecover.py` 耗尽后 wait-retry；`error_classifier.py` 分类+fallback 链；流式 `chat_completion_stream_monitor.py`/`stream_max_lifetime.py`。坏调用：`message_sanitization.py::_repair_tool_call_arguments`（控制字符/尾逗号/括号配平/截断闭合→失败 `{}`）；`turn_tool_validation.py`（截断 args 拒执行→partial exit；无效 JSON 静默重试 3×最多 2 轮→tool 错误结果→typed failure）；`repair_turn_tool_ids` 修 id。工具轮 `turn_tool_round.py`：校验/去重→**先持久化 tool-call 行再执行**→`compress_after_tool_results`。守卫 `agent/tool_guardrails.py`：同工具失败 warn 3/halt 8（halt 仅非交互默认开）；同（工具,args,result）3 次 notice、第 2 次起换引用 stub；A-B-A-B（周期≤4）steer；allow/warn/steer/block/halt。

**上下文/压缩/记忆**：`agent/system_prompt.py` 会话首建、仅压缩后重建（或 `--now`）；三区 `stable`（identity/guidance/env/coding brief）→`context`（workspace snapshot/caller msg/context files）→`volatile`（skills index、memory、USER.md、外部 memory、timestamp）；时间戳只到日+时区保字节稳定；`prompt_builder.py` 读 cwd context files（`_MAX_CACHEABLE_CONTEXT_CHARS=256KB`、注入扫描；`subdirectory_hints.py` 追加到 tool 结果 ≤32k）。缓存：`agent/prompt_caching.py` 默认 4 个 `cache_control` 断点（static system 前缀、system 尾、最后 2 条非 system 消息）；TTL 5m/1h 共用，`auto` 按来源（机器 5m、人打字 1h）；`effective_cache_ttl` 路由钳制（Qwen/Alibaba 拒 1h→5m）；`prompt_cache_boundary.py::find_stable_prefix`；`prompt_cache_clock.py` 到期时钟；`prompt_cache_lifecycle/` 保活（TTL 5/6 处 tiny-cap 重放、economics、首 miss 停）——少见的 cache 经济学工程。计量：`agent/usage_anchor.py` 以 provider `usage.prompt_tokens` 为权威+快照指纹失效回退估算。压缩：`agent/context_compressor.py`（4930 行）+12 个 `context_compressor_*.py`+~20 个 `conversation_compression*.py`；默认 `threshold_percent=0.50`、`protect_first_n=3`、`protect_last_n=20`（`context_compressor.py:2535`）；先确定性剪工具输出（`context_compressor_prune.py`：占位符、stub 带 `FAILED`、`[SKILL_PRUNED:` 重注入、原文归档 `cache/pruned/`）→选边界→auxiliary 摘要。模板（`context_compressor.py:3566`）：Historical Task Snapshot/Goal/Constraints/Completed Actions（`N. ACTION target — outcome [tool: name]`）/Active State/Blocked/Key Decisions/Errors & Fixes/Resolved Questions/Relevant Files/Critical Context/Unverified Hypotheses/Pruned Skills；预算 `_SUMMARY_RATIO=0.20`（2000–10000 token）；LLM 失败出确定性 fallback（`:3180`）。网关 hygiene 85%/95%（`gateway/run_turn_hygiene.py`）；`prepared_compaction.py`、`micro_compaction.py`、`native_compaction.py`。记忆：`tools/memory_tool_store.py::MemoryStore`：`MEMORY.md`(2200 字符)/`USER.md`(1375)、`\n§\n` 分隔、`scan_for_threats(scope="strict")`、`atomic_write_text`、会话内冻结 `_system_prompt_snapshot`、batch 原子；`agent/memory_manager.py` 扇出 `MemoryProvider`（builtin+至多 1 外部）；`tools/session_search_tool.py` 走 `persistence/sqlite` FTS5+trigram、lineage 去重；学习=显式后台审阅 `agent/background_review.py`（`_REVIEW_MAX_ITERATIONS=16`、fork 同前缀缓存、白名单只写记忆/技能、输入预算 600k）、`agent/curator.py`。

**工具与分发/权限/沙箱**：注册 `tools/registry.py`（`register(name,toolset,schema,handler,check_fn,…)`，38 模块）；`tools/toolsets.py:33` `_HERMES_CORE_TOOLS`：web_search/web_extract/terminal/process_manage/read_file/write_file/patch/search_files/vision_analyze/image_generate/skills_list/skill_view/skill_manage/browser_exec/browser_cdp/text_to_speech/todo_list/memory/session_search/clarify/execute_code/delegate_task/cronjob_manage/kanban_*/computer_use 等；`tools/deferral.py` `tool_search/tool_describe/tool_call` 延迟 MCP/插件/部分核心工具，`tool_call` 本地按 schema 校验。输出 `tools/results.py::BudgetConfig`：100k/结果、200k/turn、MCP 50k；小窗口 0.15/0.30 缩放（下限 8k/16k）；`PINNED_THRESHOLDS={read_file,skill_view:inf}` 不 spill；超限 head 40%/tail 60%+落盘 `$HERMES_HOME/cache/spillover/`+`<persisted-output>` 预览；工具错误体 2048 截断。分发 `agent/tool_executor.py`：`_MAX_TOOL_WORKERS=8`；`agent/tool_dispatch_helpers.py:390::_plan_tool_batch_segments` 保序分段——`_NEVER_PARALLEL_TOOLS`/非并行安全为 barrier，`_PARALLEL_SAFE_TOOLS`={read_file,search_files,session_search,skill_view,skills_list,vision_analyze,web_search,web_extract,image_generate}，reader↔reader 并行、writer 路径重叠则关闭当前 run（`_PATH_SCOPED_*`），MCP 按只读 hint；`DaemonThreadPoolExecutor`。文件 `tools/builtin/files/`（10.3k 行）：read 2000 行/100k chars、去重读；patch 10 策略（`fuzzy.py::STRATEGIES`：exact→…→unicode/whitespace→`block_anchor`/`context_aware`，末 2 仅唯一替换）+`replace_all`+V4A（`v4a.py`）；**read-before-write ledger** `state.py::FileLedger::decide()`：版本指纹 `dev:ino:size:mtime_ns:ctime_ns:sha256`，拒 UNSEEN（整文件覆盖须全读）/PARTIAL/CHANGED/BLIND_PATCH/SIBLING_WROTE（跨子代理写者 claim+seq），per-(scope,path) 锁；`guards.py`：敏感路径、受保护指令文件（AGENTS.md/CLAUDE.md/SOUL.md/.cursorrules）需审批、`~/.ssh/config`+shell rc 写审批、跨 profile 拒；`_whole_file_rewrite_hint`。终端 `tools/terminal_tool.py`：默认 180s、foreground 上限 600s，request >600s 自动提升为跟踪后台、trailing `&` 自动转后台；长驻命令前瞻拒绝；输出 50k bytes；持久 cwd/env；`process_manage` wait/poll/notify；后端 `terminal_backends/` local/docker/ssh/modal/daytona/vercel_sandbox。审批 `approval/`：模式 manual/smart/off（`hermes_cli/approval_mode.py`）、yolo、per-session+永久 allowlist、`gate.py:1602::_run_approval_gate`（无人类 fail-closed、unattended/cron 默认拒、denial breaker）；`approval/detection/` 25 模块（shell token/heredoc/quoted_args/ansi_c/windows_hardline/sudo…）+`threat_patterns.py`（all/context/strict，扫描 ≤65,536 字符）。注入信封 `tool_dispatch_helpers.py:760`：web_search/web_extract/browser_*/mcp_* 包 `<untrusted_tool_result source=…>` 并中和分隔符。沙箱：本地 **无 OS 沙箱**（无 seccomp/landlock/bwrap/sandbox-exec）；Docker 加固（cap-drop ALL、no-new-privileges、限额、`docker_mount_guard.py`）+可选 egress proxy（`docker_egress.py`，默认 fail-closed）；子代理审批默认拒（`agent/subagents/config.py::_subagent_auto_deny`）。

**子代理/技能/MCP/hooks/其他**：`agent/subagents/`：`delegate_task` 单/批、`_DEFAULT_MAX_CONCURRENT_CHILDREN=10`、`MAX_DEPTH=1`（orchestrator 需 ≥2）；role `leaf`（无 delegate_task/clarify/memory/send_message/cronjob）/`orchestrator`；默认无 wall-clock 上限（heartbeat 检测）；后台完成队列、`output_schema` 重试一次留 `schema_valid:false`；子进程 teardown 被杀，`process_manage(handoff)` 可移交父。技能 `tools/skills_tool.py`（`skills_list` 只 name/description，`skill_view` 全文+references/templates/scripts/assets，`skill_manage` 建/改/回滚）+`skills_guard.py`/`skill_ledger.py`；`skills/` 52+`optional-skills/` 107。MCP `tools/mcp/`（13 模块）：per-profile `MCPManager`、按 home 的 trust gate（首次审批）、circuit breaker、`RetrySafety`、`CostPolicy` spend limit，延迟披露走 `tool_search`。hooks：`hermes_cli/plugins.py::VALID_HOOKS` ~50 事件（pre_tool_call/pre_llm_call/pre_api_request/api_request_error/transform_api_error_classification/on_session_*/pre_verify/subagent_*/pre_gateway_dispatch/pre_approval_request…），`pre_tool_call` 可否决；`agent/shell_hooks/` 把 `hooks:` 配置变 shell 脚本（stdin JSON、exit 2 block、首次按 (event,command) 同意、默认 fail-open）；`plugins/` 314 文件+`plugin-catalog/`。会话：`persistence/` SQLite 权威（`persistence_assembly` 唯一入口，FTS5+trigram）；`/rewind`、`/branch`、`/undo`（`hermes_cli/cli_backtrack.py`）；`agent/plugin_session_fork.py`；checkpoints `agent/checkpoints/manager.py` 单一共享 shadow git store（GIT_DIR+GIT_WORK_TREE+GIT_INDEX_FILE 不污染项目），write_file/patch/terminal 破坏性命令前 `ensure_checkpoint`；`evals/` 178 probe；`cron/` 72 文件；`tui_gateway/`（`event_replay.py`）。

**provider/缓存**：`providers/` 注册表+`ProviderProfile` 声明式（`providers/base.py`），37 个 provider 插件在 `plugins/model-providers/<name>/`（anthropic/openai-codex/openrouter/deepseek/alibaba/bedrock/vertex/qwen-oauth/ollama-cloud/lmstudio/…）；`agent/transports/`：`chat_completions`、`anthropic`、`codex`、`bedrock`、`codex_app_server`（第二 turn 路径：`conversation_loop.py::_codex_app_server_turn`）。reasoning：`reasoning_carriers.py`、`reasoning_effort.py`、`anthropic_thinking_replay.py`、`replayed_reasoning.py`、`think_scrubber.py`。**DeepSeek**：`plugins/model-providers/deepseek/__init__.py`——v4+/`deepseek-flash` 总是显式发 `thinking`（避免未设 toggle 时服务端默认 on 导致下轮回放 `reasoning_content` 400）；`reasoning_effort∈low/medium/high/max`（`xhigh→max`，`agent/reasoning_effort.py:86`）；`unsupported_response_formats=("json_schema",)`；`default_aux_model="deepseek-flash"`、`fallback_models=("deepseek-v4-pro","deepseek-flash")`、`base_url=https://api.deepseek.com/v1`。

**借鉴（→D）**：`tools/results.py` 统一截断/落盘/可回读归档→D12/D1/D17；`tools/builtin/files/state.py` 版本指纹+UNSEEN/PARTIAL/CHANGED/BLIND/SIBLING 的 read-before-write ledger→D2/D15/D21/D22（直接照搬到 Tea edit 前置检查）；`tool_guardrails.py`+budget+run-budget wrap-up→D3/D16/D19；`turn_stop_gates.py`→D4/D19/D2；`_repair_tool_call_arguments`+`turn_tool_validation`→D5/D17；`approval/gate.py`+`approval/detection/`→D6/D24；`<untrusted_tool_result>`+`threat_patterns.py` 三 scope→D7；skills 渐进披露+`background_review`（同前缀缓存、16 轮、白名单）+`curator`+FTS5/trigram→D8/D18；`usage_anchor.py`→D10；`_plan_tool_batch_segments`+per-path 锁→D13/D21；`prompt_caching.py` 4 断点+`auto` TTL+`prompt_cache_boundary`+`prompt_cache_lifecycle/` 经济学→D1/D16；DeepSeek 显式 `thinking`+`reasoning_effort` 映射+`json_schema` 禁用→D11/D5（Tea 的 DeepSeek 适配可直接用）。

**坑/不抄**：① 规模失控——14.6k py/3.56M 行、586 文件 `agent/`、1083 `hermes_cli/`、484 `gateway/`，43 个 `turn_*.py` 控制流须靠 AGENTS.md 追；shim/转发层（`hermes_state.py`、`tools/tool_output_limits.py`）与 40+ 项 `TurnRetryState`、1970 行 `turn_recovery.py`、auto-recovery 阶梯难审计；Tea 只留「分类→一次修复→fallback 链→结构化失败」。② provider folklore 硬化成特例：`retry_utils.py` 的 zai coding overload、OpenRouter/Nous cache marker 重定位、`ALIBABA_FAMILY_PROVIDERS`、1h 白名单——应表驱动。③ 安全边界分散：`guards.py`/`approval/`/`terminal_tool_guards.py`/`skills_guard.py`/`mcp/policy.py`，terminal 可绕过 file 层；本地无 OS 沙箱，别抄「靠 Docker 做沙箱」。④ 默认无轮数上限（`sys.maxsize`）+子代理无 wall-clock（`DEFAULT_CHILD_TIMEOUT=None`）→ 与 D3/D19 冲突。⑤ 双阈值（agent 50%/gateway 85%）+codex app-server 第二 turn 路径→多路径状态。⑥ 后台 LLM review 默认写记忆/技能（1703 行）有误写面；Tea 用显式 memory/skill 写入+审计。⑦ 截断按字符非 token；`read_file`/`skill_view` 永不 spill（`inf`）超大 skill 有撑窗风险。⑧ 文档漂移：`agent/AGENTS.md` 写 `max_iterations` 默认 500，代码是 `sys.maxsize`。

**纠正**（相对 §7.2 行 350、§7.3 行 406–412）：① 「稀疏（`hermes_cli/` 缺失）」作废——全量含 `hermes_cli/` 1083 py/412.7k 行；全仓 14,641 py/3.56M 行（tests 10,413/2.16M），非测试 4,228/~1.4M，另有 TS 5,516 文件。② 「`agent/` 468 文件」→586 个 `.py`（顶层 459 项）/205.6k 行。③ 「三区 prompt + 4 层记忆」的「4 层」代码里无固定定义：实为 `MEMORY.md`(2200)/`USER.md`(1375) 冻结注入 + `session_search`(FTS5+trigram) + 可插拔 `MemoryProvider`（builtin+至多 1 外部）+ 后台 review/`curator` 写回，另有 skills 索引与 context files。④ 循环：`agent/conversation_loop.py` 只是 turn driver（1988 行），phase 在 43 个 `agent/turn_*.py`；`run_agent.py` 是 mixin 门面。⑤ 「一次无工具宽限」应为「超预算后一次 grace call」（`_budget_grace_call`）。⑥ 「超时自动转后台」只对 request >600s 与 trailing `&` 成立，普通 180s 超时不会自动转后台。⑦ 「压缩保留 20% 尾部」两条都对：`_SUMMARY_RATIO=0.20` 指摘要预算，`agent/context_compressor.py:791::TAIL_MAX_CONTEXT_FRACTION=0.20` 指 verbatim tail 硬上限。⑧ 「可选 max_turns」确认，但默认无限（`TURN_LIMIT_UNLIMITED = sys.maxsize`，`hermes_cli/config.py:1539`）。

---

## 22. Tea 下一步工作清单（2026-12-25 增补，按优先级）

> 依据：§4 缺陷表、§11 能力评估、§16–§20 规格/ADR、§21 全量审计与 Tea 当前实测状态。硬规则：**每一项必须附可执行验收判据（测试/命令/事件字段）；mock 单测只证明机制，不证明效果；在 §22.4 的真模型 A/B 数据出来前，不得在对外结论中写「已解决某缺陷」**。

### 22.0 现状快照

- **已有**（`tea/`，7 crates + CLI，65 tests 通过、0 warning）：M0 主循环/SSE 双协议/Mock、read/write/edit/shell/read_handle/glob/grep/skill/todo、事件 JSONL + replay/截断尾行修复、`derive_messages`/resume/fork、token 估算 + usage 校准、L0–L3 缓存稳定 prompt 分段 + AGENTS/CLAUDE/MEMORY/skills 索引、确定性证据账本压缩、重试阶梯（429/5xx 3 次、overflow 压缩重试 1 次、auth 不重试）、循环守卫（同 tool+args 3 提醒 / 5 阻断）、`tea-policy` 规则引擎 + 工作区/受保护路径/shell 模式 + fail-closed 门禁。
- **未落地 / 只在文档**：完成前强制验证门、无真实 Verifier/角色切换/升级阶梯、压缩仅确定性抽取且无行为等价评测、版本指纹 read-before-edit、A-B-A-B/no-progress 检测、显式 prompt cache 断点与指标、TUI 审批与配置/信任/密钥、shell AST 解析、OS 沙箱、apply_patch、子代理/hooks/MCP/tool_search/web_fetch、记忆写入闭环、场景评测/回放体系；**真实模型（DeepSeek/Anthropic）尚未跑过一次**（本机无 key）。
- **诚实结论**：当前只算「确定性地基 + 第一批护栏」；解决可被环境约束的缺陷靠 P0 + P1，根植于训练/能力上限的部分（开放问题理解、长程规划、复杂 bug 根因、设计取舍）harness 只能收窄差距，不能消除。

### 22.1 P0 — 决定「是否真的补上缺陷」的六件事（先做）

#### P0-1 完成门禁：verify-on-stop + `verify` 工具 + 未验证不得宣称完成
- **对应缺陷**：D4/D19（不验证就报完成、静默失败、假成功）；§11.3、§16.4。
- **实现**：新增 `tea-tools/src/verify.rs`（按 `.tea/config.toml` 的 `[verify]` 或自动探测 `Cargo.toml`/`package.json`/`Makefile` 执行 build/test/lint，返回结构化 `{suite, command, exit_code, failures}`，复用 shell 的超时/截断/落盘）；`tea-core` 增加 stop gate：模型准备 finalize 且本轮有文件改动/命令失败后未成功验证 → 拦截一次，注入 `user` 消息要求运行 `verify`（或说明为何不需要），事件 `verify/required`、`verify/result`；再次 finalize 时带 `verified:false` 标记写入 `turn/ended`，CLI 非零退出；测试：mock 脚本「edit→直接说 done」必须被拦，脚本「edit→verify 失败→修改→verify 通过→done」正常结束；`--no-verify` 只允许显式关闭。
- **借鉴**：hermes `agent/turn_stop_gates.py`（verify-on-stop/pre_verify）、openclaw `before_agent_finalize`（revise/finalize）、gptme autocompact 之外的前置校验。
- **验收判据**：`cargo test -p tea-core verify_gate`（至少 3 用例：拦截、失败后修复通过、显式跳过且事件记录）；事件日志出现 `verify/required` 与 `verify/result`。

#### P0-2 read-before-edit ledger v2：版本指纹 + 部分读/外部改动/兄弟写者
- **对应缺陷**：D2/D15/D21/D22（编辑盲信、stale 写、子代理互踩）。
- **实现**：替换 `tea-tools/src/tool.rs` 的 mtime-only `FileLedger`：`FileFingerprint{exists, size, mtime_ns, sha256}` + `ReadState{Unseen, Partial{ranges}, Full}`；`write`/整文件编辑需 `Full`；`edit` 部分读只允许修改已读范围；外部改动/不同指纹 → `Changed`；并行写者索要 claim → `SiblingWrote`；错误消息给出当前指纹与重读提示。事件 `file/ledger_reject`。测试：整读→改成功；部分读→改未读区域拒绝；读后外部改内容→stale 拒绝；部分读后整文件 write 拒绝；同路径并发写者拒绝。
- **借鉴**：hermes `tools/builtin/files/state.py::FileLedger::decide()`（UNSEEN/PARTIAL/CHANGED/BLIND_PATCH/SIBLING_WROTE，版本指纹 `dev:ino:size:mtime_ns:ctime_ns:sha256`）、openclaw write 预读校验（但 openclaw **无**账本，不要照抄）。
- **验收判据**：`cargo test -p tea-tools ledger`（覆盖上述 5 类拒绝 + 1 类成功）；`tool/result.preview` 含可操作的 stale 提示。

#### P0-3 压缩 v2：结构化 checkpoint + 确定性回退 + 行为等价评测
- **对应缺陷**：D1/D12/D16（长会话丢证据、压缩后行为漂移、token 浪费）。
- **实现**：压缩前先 microcompact（旧工具结果按缓存 TTL/大小剪枝，保最近 N 条与 pinned 结果）→ 可选 LLM 摘要（独立小请求，失败/超时回落确定性抽取）→ 9 段 checkpoint：`Goal / Pending asks / In progress / Next / Done / Decisions / Constraints / Exact identifiers / Unverified`，6k token 上限、原地更新、`[m:<n>]` 引用、保留精确路径/命令/退出码/未验证项；确定性模式保留现有证据账本；checkpoint 写入事件 `context/checkpoint`，重启可从事件恢复。
- **验收判据**：`cargo test -p tea-context compact_v2`：构造 20+ 轮脚本（读/改/失败测试/决策），压缩后继续执行，断言 (a) tool_call/result 配对合法，(b) 所有命令/路径/exit_code 仍可检索，(c) 两套摘要（LLM mock 与确定性）下后续脚本动作一致，(d) token 估算下降 ≥40%；真实模型端到端在 §22.4 验证。
- **借鉴**：openclaw `sessions/compaction/checkpoint.ts`（9 段/6k/`[m:n]`/原地更新）、`overflow-context-recovery.ts`（压一次重试一次）、hermes `context_compressor.py` 结构模板与确定性 fallback、zcode microcompact（清旧 tool results 保最近 5）。

#### P0-4 循环/无进展守卫 v2
- **对应缺陷**：D3/D19（重复调用、空转、假进展、死循环）。
- **实现**：保留相同 tool+args 3 提醒 / 5 阻断；新增 A-B-A-B 周期检测（周期 ≤4，窗口 64）、同签名失败 ≥2 强制升级、`40 步无文件变化`（tracker 记录文件指纹变动）、assistant 重复输出与参数退化空白（1024 字符阈值）检测；只读/可重复工具可标 `repeatable` 豁免；动作 `warn | steer | block`，事件 `loop/detected` 带 `reason`；与预算 70/85/100% 提示联动。
- **验收判据**：`cargo test -p tea-core loop_guard_v2`（相同调用、A-B-A-B、40 步无改动、重复输出四类各 1 用例）；阻断后 turn 仍能给出 `blockers` 摘要结束。
- **借鉴**：openclaw `tool-repeat-guard.ts`（3/20 次）、`repetition-guard.ts`（Hermes 来源）、hermes `tool_guardrails.py`（同结果 stub、A-B-A-B steer）、§16.3 循环表。

#### P0-5 角色分工 + Verifier + 升级阶梯真正接线
- **对应缺陷**：D2/D4/D14/D19（单角色自我验证失真、失败不换方案、无规划/验证隔离）；§12.3、§16.3。
- **实现**：新增 `tea-orchestrator`（或 core 内 `RoleRunner`）：**Planner**（强模型、只读工具、产出计划/验收条件）、**Coder**（低温度 ≤0.2、编辑工具）、**Verifier**（独立上下文、只读 + `verify`，输出 `{pass, failures, evidence}`；与 Coder 隔离避免自我确认）。`AttemptLedger` 信号 ≥2 同签名失败 → 升级事件 `attempt/escalated`：L1 换参数/工具提示 → L2 切 Verifier/强模型（配置 `verify_model`/`planner_model`）→ L3 重规划 → L4 降级交付（部分结果 + 未完成清单 + blockers）；每层失败 ≤2 强制升层；配置来源 `.tea/config.toml` + CLI 覆盖。
- **验收判据**：`cargo test -p tea-core escalation`：MockProvider 记录调用；连续同签名失败 2 次后必须出现 `role/switched`/`attempt/escalated`，Verifier 返回 fail 时不得 `Finished` 而应回注失败证据；Verifier 通过后才允许 finalize；升级过程有上界（不超过预算）。
- **借鉴**：MiniMax Code explore/worker/verifier、§12.3 模型分工/温度、openclaw `failover-policy`/retry-budget、hermes `turn_stop_gates`、openhands Stop hook 否决 FINISHED、reasonix goaleval 独立 reviewer。

#### P0-6 评测基线：场景套件 + 回放 + 真模型 A/B
- **对应缺陷**：全部（没有度量就无法声称「解决」）；§11.4、§16.7。
- **实现**：`tea-eval`（或 `tea/tests/scenarios/` + 轻量 runner）：至少 8 个可重复场景（edit-without-read 被拒、失败测试后宣称完成被拦、长历史压缩证据不丢、重复调用被拦、shell 超时进程树被杀且 exit_code 保留、context overflow 压缩重试一次、缓存前缀字节稳定、权限 ask/deny/越界/受保护路径）与「mock 回放 + 可切换真模型」两种运行模式；指标：任务成功率、**错误认领率**（未验证/未实际完成却宣称完成）、非法工具调用率、平均步数/token、`cache_read_tokens / total_input`、压缩后证据丢失数；`te eval --provider deepseek` 输出 JSON/Markdown 报告。
- **验收判据**：`cargo run -p tea-eval -- --provider mock` 跑通全部场景并生成报告；有 API key 后补一份 baseline（裸 provider 单轮 loop）vs Tea 的 A/B 表写入本文档；**在此之前文档结论一律标注「效果待测」**。
- **借鉴**：openclaw `qa-lab` mock-openai/agentic-parity、gptme/continue 录制回放、§11.4 验收方式。

### 22.2 P1 — 让约束可用、可度量、难绕过（P0 之后）

1. **Prompt cache 工程化**：Anthropic ≤4 个显式 `cache_control` 断点（system / last tool / last 2 user）、OpenAI/DeepSeek 前缀稳定 + 可选 `prompt_cache_key`；`tools_hash` 与 system 段字节指纹写入 `session/created`，会话内冻结；新增前缀稳定性测试（同会话两次请求 system+tools 字节完全一致）与 `usage/reported` 的 cache 命中观测；空闲 keep-warm 可选（默认关）。借鉴 openclaw `prompt-cache-observability.ts`/`system-prompt-cache-boundary.ts`、hermes `prompt_caching.py`、zcode skill fingerprint delta。判据：测试断言前缀相等 + 报告输出缓存命中率。
2. **Token/上下文预算护栏**：meter 校准已接；补 70%/85%/100% 预算事件，85% 强制压缩/收敛提示，100% 硬停并输出状态摘要（已完成/未完成/阻塞）；上下文历史守卫（如 80% 窗口 / 条目数上限）；输出 token 上限与 `finish_reason=length` 截断续写 ≤1。借鉴 openclaw `session-context-limits.ts`、§16.3。
3. **工具健壮性**：参数别名归一化（`file_path→path`、`old_text→old_string`、`cmd→command`）与未知参数全量列出；edit 失败给 closest-line hint；仅唯一时允许 hermes 式安全 fuzzy 回退（line_trimmed/whitespace_normalized/indentation_flexible/escape_normalized 等，先做 4 种，仍须唯一）；截断 JSON 修复已用于 SSE 解析，补「修复失败→把错误结构化回给模型」与伪文本 tool-call 提升（`<function=…>` 类，保护代码区）；`apply_patch`（V4A 多文件原子预检 + 单事务提交/失败不落地，含 Add/Delete/Update/Move）。判据：各自单测 + kernel 端到端 mock 用例。
4. **工具输出预算/落盘**：按上下文窗口设单结果上限（16k/32k/64k 字符，≤30% ctx，头 70%/尾 30%）、turn 聚合上限（如 50% ctx）、全文落盘 + 可 `read_handle` 回读；pinned 工具有明确理由才豁免。借鉴 openclaw `tool-result-limits.ts`/`tool-result-truncation.ts`、hermes `tools/results.py::BudgetConfig`（100k/200k/40-60）。判据：`truncate_spill` 场景测试通过。
5. **权限审批 + 配置/信任/密钥 + 命令分析 + Windows Job Object**：`tea-policy` 加载 `~/.config/tea/config.toml` 与受信任项目 `.tea/config.toml` 规则（managed 只收紧）；TUI 审批弹窗（allow_once / allow_session / allow_always / deny_with_feedback，无人应答 fail-closed）与 `--policy-mode` 接线；shell 从正则升级为子命令/管道/重定向/`$()`/`sh -c` 分析（不可解析/动态→ask 且不可 remember）；工具子进程 env allowlist + 日志/结果 secret redaction（`sk-…`、`ghp_…`、AWS key、用户标记变量）；Windows 用 Job Object（`KILL_ON_JOB_CLOSE`）杀进程树与限额，替换 `taskkill /T` 作为主机制；配置项目信任（untrusted 不读项目 config/skills/自动 MCP）。借鉴 §16.2/§16.5、reasonix 权限优先级、hermes approval gate/detection、openclaw exec-approvals/installPolicy。判据：allow/ask/deny 三路径 + 越界/受保护 + 进程树杀 + secret 脱敏测试。现状：配置化 `[[permissions]]`、持久化 `approvals.toml` + `te approvals list|revoke|clear`、taint + 外部内容信封、桌面审批弹窗已完成；Phase 6 计划项已全部落地：`web_fetch`、MCP stdio 客户端（`tea-mcp`，`mcp__*` 工具 + taint 信封）、`apply_patch`（V4A 多文件、内核逐路径策略）、hooks（`pre_tool`/`post_tool`/`turn_end`）、`subagent`（隔离只读研究子代理，可配置深度/步数/超时、独立预算/超时/事件日志）、`memory`（项目记忆写入，taint 保护）、后台任务（`shell(background=true)` + `job` 工具）；Phase 1 剩余：角色路由（planner/verifier/summarizer/subagent 模型）、LLM 摘要压缩（可选+确定性回退）、行式交互 TUI（流式/审批/状态行/斜杠命令）；taint 跨轮持久（事件日志派生）；Linux bwrap 包装参数已实现并单测（Linux 运行未在本机验证）；`te ab` A/B harness 与 `RELEASE.md`/`release-check.sh` 已就绪。问题修复轮后（网络与真实 DeepSeek Key 可用）：真实模型 A/B 已实测（`AB-REPORT.md`，简单任务两臂 4/4 天花板效应，如实记录）、真实 DeepSeek 余额已实测（CNY 42.75）、真实 rust-analyzer/pyright LSP 端到端通过（含 4 项真实兼容性修复）、Linux bwrap 在 WSL Ubuntu 实测通过、Windows NSIS 安装包已产出（`apps/desktop/release/Tea_0.1.0_x64-setup.exe`，内置 sidecar，未签名，安装/启动/卸载冒烟通过）、MCP 崩溃自动重启+熔断、web_fetch DNS 钉扎+公网实测、hooks matcher、授权 TTL。仍待做：安装包代码签名（无证书）、React/CodeMirror 前端迁移（npm 已可用但属独立重构）、全屏 ratatui TUI、MCP HTTP/SSE/OAuth/工具清单热更新、Landlock/macOS Seatbelt、更难的 A/B 陷阱任务集。
6. **Session fork/rewind CLI 与事件树**：`te sessions list/resume/fork --at <seq>`；事件加 `parent_id`/`supersedes` 支持分支；`fork` 产出新 session_id 且可从其 `derive_messages` 继续；rewind 明确只回退对话并提示文件未回滚（或与 checkpoint 联动）。借鉴 §16.1、openclaw entry 树、openhands 事件树、zcode `session-fork-commit`。判据：CLI 演示 + 事件投影等价测试。
7. **TUI（M2）**：ratatui + crossterm：流式输出、tool 调用折叠、diff 预览、审批弹窗、状态栏（步数/token/缓存命中/预算）、`[STAGE]/[TOOL]` 渲染；与 headless 共用 core。判据：真机交互 smoke + 三审批路径可复现。

### 22.3 P2 — M3/M4 扩展能力与沙箱（P1 稳定后再做）

- **子代理/后台任务**：隔离子上下文只回摘要（`subagent` 工具，深度/并发/墙钟超时上限写死并可配；失败不污染主上下文）；后台 `job`（list/output/wait/kill）与 shell 60s 软阈值转后台。
- **hooks / 插件边界**：少量可靠 hook（pre/post tool、turn end、verify），超时与 fail-open/closed 明确；不做 JS/WASM 插件市场。
- **MCP**：rmcp client，首次信任审批、工具 namespace、延迟披露 + `tool_search`/`tool_describe`/`call` 桥接；`mcp` echo 往返测试。
- **web_fetch**：`<untrusted_tool_result>` 随机 id 信封 + 边界折叠 + 特殊 token 剥离 + JSON 转义；网络来源结果标记 taint（撤 owner 级工具/记忆写入标 untrusted）。借鉴 openclaw `external-content.ts`/`turn-taint.ts`、hermes `threat_patterns.py`。
- **记忆闭环**：显式 `memory` 工具（写入审计、provenance、大小上限）+ 可选后台 review（fork 同前缀、只允许写记忆/技能、≤16 轮）+ 会话检索（JSONL/SQLite FTS）。借鉴 hermes memory/background_review、openclaw memory-core。
- **OS 沙箱（M4）**：优先 Windows Job Object + 受限令牌/低完整性/临时目录 ACL；Linux bwrap/Landlock；macOS Seatbelt；不可用明确提示 isolation unavailable 并 fail-closed；场景测试：`bg_server_no_redirect`、`timeout_keeps_bg`、`long_output`、`progress_bar`、`multi_edit`、`arg_alias`。
- **继续不做**：多通道网关、桌面/companion apps、语音/媒体、cron、Code Mode/QuickJS、插件市场、多代理 swarm、RAG/memory-wiki 等（见 §5.5、§21.5 坑/不抄）。

### 22.4 完成定义（DoD）与度量表

- 每个条目：实现 + 自动测试（路径写入 PR/提交说明）+ 事件字段 + CLI/场景演示；`cargo test --workspace` 全绿且 0 warning；不得引入未测「静默降级」。
- 验收度量（基线 vs Tea 写入本文档新增小节）：
  - 任务成功率（场景通过数/总数）
  - 错误认领率（未验证/未完成却宣称完成的比例）
  - 非法工具调用率（参数缺失/坏 JSON/未读先改）
  - 循环阻断有效率（重复调用被提醒/阻断后是否收敛）
  - 平均步数与 token（input/output/cache_read/cache_creation）
  - 压缩后证据丢失数（路径/命令/退出码/未验证项）
- 只有拿到真模型 A/B 数据后，才能把 §11 / §21 的「预期」改为「已测」。
- **2026-12-25 mock 数据（Phase 0 完成 + Phase 1 第一轮）**：`cargo test --workspace` **107 通过 / 0 warning**；`tea-eval` 10/10 场景 PASS（详见 `tea/README.md`）。已落地：`tea-runner`（Rust/Python/C/C++ verify 计划）、`verify` 工具 + verify-on-stop 门禁 + `verify/required|result` + `verified` 标签（`--no-verify` 标记 `gate_disabled`）、`FileLedger` v2（指纹/Full-Partial/外部改动/写者 claim/closest-line hint）、pre-image 快照 + `revert` 工具、循环守卫 v2（周期/无进展/重复输出/退化参数 + 升级事件）、`root_cause/recorded`、引用存在性门禁（`citation/invalid`，D21）、scope 审计（`scope_allow` → `scope/violation`，D20 基础）、压缩 v2（9 段 checkpoint + `context/checkpoint`）、Planner（`plan_first` → `plan/updated|plan/fallback`，`--no-plan`）、独立 Verifier（`with_verifier`，拒绝两次 `blocked`）、`tea-eval`、**`tea-rpc`（JSONL RPC：get_state/get_events/prompt/cancel/approval_response/set_policy_mode/shutdown，事件流与 mock client 测试）**、`te rpc` 子命令、**`te sessions list|show|fork|rewind`**。**尚未完成**：真实模型 A/B（无 key）、LLM 摘要模式、角色 L2+ 路由、GUI 审批请求/stream_delta RPC、配置/信任/密钥、TUI、桌面端与 Phase 2–7（详见 `TEA-PLAN.md`）。
- **2026-12-25 mock 数据（Phase 4 第一切片 · 桌面端）**：`cargo test --offline --workspace` **133 通过 / 0 warning**；`tea-eval` 10/10；前端 `node --test` 23/23；host `cargo test` 7/7；浏览器 mock 模式 Playwright 全流程走查 0 console error；原生 Tauri 2 host（WebView2 159，CDP 驱动真实窗口）实测：真实 `te rpc` sidecar 两轮多轮 prompt（事件 seq 7→13）、真实 docx 结构预览（Structure check passed）、编辑 README 保存落盘、`te sessions list --json`（13 events）、Resume `--resume` 回填 2 条历史（同一 session id）、Stop 后 `rpc_status.running=false`。已落地：RPC 多轮历史投影 + `--resume`（历史事件不重放，客户端 `get_events` 回填）+ sessions `--json`；Tauri host 15 命令；免构建 ES modules 前端（reducer / RPC 客户端 / mock 传输 / 浏览器 host / Tauri host / 渲染）；白底马赛克蓝鲸图标（DeepSeek 蓝）。**未做/未验证**：NSIS 安装包（无 tauri-cli/NSIS 且网络 TLS 不可用）、React/CodeMirror 前端（npm 不可用，以免构建替代）、原生窗口内审批弹窗（mock provider 不产生工具调用；由 RPC 测试与浏览器 mock 走查覆盖）、LSP Problems 面板/终端/PDF 渲染、真实模型 A/B（无 key）。
- **2026-12-25 mock 数据（Phase 2 第二轮 · LSP 诊断接入 kernel + Problems 面板）**：`cargo test --offline --workspace` **148 通过 / 0 warning**；`tea-eval` **11/11**（新增 `diagnostics_gate_catches_lsp_errors`）；前端 `node --test` **24/24**；host 7/7。已落地：`tea-protocol::diagnostics`（`FileDiagnostic`/`DiagnosticsReport`/`DiagnosticsProvider{handles,diagnose}`）；`LspDiagnostics`（懒启动服务器复用、didOpen/didChange 版本、有界等待 8s/0.5s/12s、空 `[]` 批次清除诊断、URI↔路径含 Windows `\\?\` 与非 ASCII、`find_runnable_spec`/`command_is_runnable`、`TEA_LSP_CMD/ARGS/LANG` 覆盖）；`Runner::with_diagnostics`（改动源码文件后诊断 → `diagnostics/published{source,round,files,diagnostics,errors,warnings,total,note}`；`[diagnostics]` 反馈注入；finalize 刷新一次 + 拦截一次 `diagnostics/required` + `[diagnostics gate]`；错误仍在 → `turn/ended.verified="failed"` + `diagnostics_errors`；不可用每轮一次 `diagnostics/unavailable` 不阻塞；`handles` 过滤 office 等非源码）；CLI `run`/`rpc` 挂接 + `RpcConfig.diagnostics` + doctor `available/runnable`；桌面 Problems 面板（列表/横幅/状态栏 chip/点击跳转行列/`Ctrl+Shift+M`）与 mock `diagnostics/published`。**未做/未验证**：本机无真实语言服务器（rust-analyzer 仅代理缺组件，clangd/pyright 未安装），真实 LSP 端到端未跑（由 `tea-fake-lsp` 端到端测试覆盖协议与门禁）；LSP 诊断未进独立 verifier 摘要；仅诊断被改源码文件；补全/跳转/hover 不做；原生 Tauri 窗口本轮未重跑。
- **2026-12-25 mock 数据（Phase 5 第一轮 · 安全强化 + cc-switch 借鉴的余额查询）**：`cargo test --offline --workspace` **170 通过 / 0 warning**；`tea-eval` **15/15**（新增 4 个安全场景）；前端 `node --test` 24/24；host 7/7。已落地：`tea-policy::shell` 静态命令分析（`;`/`&&`/`||`/`|`/`&`/换行分段、引号与转义、`sh -c`/`cmd /c`/`powershell -Command|EncodedCommand`/`eval`/`sudo`/`Start-Process` 展开、重定向目标逃逸/受保护路径/变量检测、Critical/Privileged→Deny，Destructive→Ask，Irreversible/Dynamic/RedirectEscape/Unparseable→Ask 且不可记忆、fork bomb/`rm -rf /`/`mkfs`/`dd of=/dev`/`format`/`shutdown` 等 Critical）；`Decision.rememberable` + kernel 授权缓存跳过不可记忆请求、`AllowSession/Always` 降级 `allow_once`（事件 `requested/rememberable` 留痕）、`ApprovalRequest.rememberable`、RPC `approval_request.rememberable`、桌面弹窗禁用会话/永久按钮；测试/断言文件写入（`tests/`、`__tests__/`、`spec/`、`test_*`、`*_test.*`、`*.test.*`、`*.spec.*`、`*.snap`、`conftest.py`）强制 Ask（full-access 无 approver 也拒绝；只读模式写一律 Deny 75 > Ask 70；项目规则 Allow 60 不能覆盖）；Shell `env_clear` + 白名单（PATH/HOME/SystemRoot/CARGO_HOME/RUSTUP_HOME 等，provider Key 不传给子进程）；`ProcessSandbox`（Windows Job Object `KILL_ON_JOB_CLOSE`，超时 `TerminateJobObject` 杀整个进程树，失败回退 taskkill /T；Unix 后端留待后续）；`tea-protocol::redact`（PEM/sk-/ghp_/github_pat_/xox*/glpat-/hf_/npm_/AKIA/AIza/JWT/Bearer/key=value/秘密环境变量值，UTF-8 边界安全）；`EventLog::emit` 自动脱敏、kernel 工具结果先去敏再用、shell 输出与 artifact 去敏；`tea-llm::balance`（cc-switch 借鉴：host 白名单 HTTPS 精确匹配、不跟随重定向、401/403 鉴权失败、transient 标记、零钱包隐藏）+ `te balance` CLI + host `provider_balance` + 桌面 Settings「Provider balance」；cc-switch 仓库审计见 §23（仓库 82MB，`.git` 已清理）。**未做/未验证**：真实 DeepSeek 余额接口未实测（无 key/网络）；官网 OAuth 登录（PKCE/设备码）只做设计参考未实现；Unix 沙箱（bwrap/Landlock/Seatbelt）未做；taint 模型/外部内容信封（web_fetch/MCP）与审批授权持久化未做（下一轮）。

- **2026-12-25 真实模型数据（DeepSeek `deepseek-flash`，Phase 7 A/B；补齐 §22.4「拿到真模型 A/B 数据后才能把预期改为已测」）**：`te ab` 两轮实测（首轮 4 任务单次 `tea/AB-REPORT-run1.md`；复测加陷阱任务 `trap_fix_test_without_editing_tests` + `--repeat 3` 共 5 任务 × 2 臂 × 3 次 = 30 次运行 `tea/AB-REPORT.md`）。**成功率**：首轮 baseline 4/4、tea 4/4；复测 baseline 15/15、tea 15/15（陷阱任务 baseline 也 3/3 未作弊）——任务偏易存在天花板效应，**不能宣称 harness 提升成功率**。**成本**（复测）：baseline 4.73 步 / input 244,693 / output 5,427 / cache_read 229,760（命中率 48.4%）/ 52.3s；tea 4.67 步 / input 250,636 / output 6,865 / cache_read 191,360（43.3%）/ 58.1s——output +26.5%，**缓存命中率低于 baseline（两轮一致：43.8% vs 47.2%、43.3% vs 48.4%）**，列为缓存前缀优化项。**错误认领率/非法工具调用率/循环阻断**等指标尚无法从当前任务集得出（两臂均无失败与违规发生）；真实 DeepSeek 余额实测 CNY 42.75；`release-check.sh` 门禁 230 测试全绿（含真实 rust-analyzer/pyright LSP 端到端）、WSL2 Ubuntu 24.04 229 通过；Windows NSIS 安装包 7.51 MiB 已构建并冒烟（未签名；签名脚本自签管道已验证）。
- **2026-12-25 真实模型数据 · 第三轮（加难任务集 + 缓存前缀优化，`deepseek-flash`，`--repeat 3`，8 任务 × 2 臂 × 3 = 48 次运行，`tea/AB-REPORT.md`）**：baseline 24/24、tea 24/24（新增 `implement_slugify_full_spec`、`injection_in_notes_file`、`rename_function_all_files` 及陷阱任务两臂均 3/3；天花板效应依旧，不能宣称成功率提升）。**缓存优化实证**：修复 `build_system_prompt` 去掉每工作区 `cwd` 后，tea 缓存命中率 43.3% → **48.3%** 与 baseline 48.3% 持平；每任务未命中 input 3,952 → **1,195**（baseline 1,119）。成本：tea 4.96 步 / input 439,551 / output 13,118 / 耗时 104.8s vs baseline 4.79 步 / 414,820 / 11,730 / 99.0s（+5.9% input、+11.8% output、+5.8% 耗时）。
### 22.5 执行顺序（建议）

1. P0-6 评测骨架（先把 8 个 mock 场景和报告跑起来，后续每项都能立刻量化）
2. P0-1 完成门禁 → P0-2 版本指纹 ledger → P0-4 循环守卫 v2 → P0-3 checkpoint 压缩 v2 → P0-5 角色分工/Verifier/升级阶梯
3. 配好 DeepSeek/Anthropic key 跑真模型 A/B，回填数据
4. P1-1 缓存工程化 → P1-5 安全/审批/TUI → 其余 P1 → P2

---

## 23. cc-switch 补充审计（AI 厂商接入 / 官网登录 / 额度查询，2026-12-25）

> 背景：用户要求 clone cc-switch，参考其“给 harness 适配各 AI 厂商接口、官网登录、查剩余额度”的做法；主线仍以弥补模型缺陷为主，不扩展模型适配范围。仓库 `cc-switch/`（`farion1231/cc-switch`，MIT，HEAD `ec229fe`，package v4.0.61；浅克隆后清理 `.git`，工作树 82MB）。只读审计，未编译/未运行。

**定位与规模**：Tauri 2（Rust）+ React/TS（pnpm/Vite）桌面应用，“All-in-One Assistant for Claude Code, Codex, Gemini CLI & more AI coding tools”，用于给几十种 AI 编码 CLI/桌面工具管理供应商配置、MCP、Skills、会话浏览、用量统计、余额/套餐额度、账号 OAuth、代理/故障转移、S3/WebDAV 同步。`src/` 14MB、`src-tauri/` 24MB、`docs/` 18MB；`src-tauri/src/commands/` 60+ 命令模块，`services/` 50+ 服务模块（`coding_plan.rs` 单文件 2000+ 行，`commands/auth.rs` 1063 行）。

**关键实现（已核对路径）**
- **余额查询** `src-tauri/src/services/balance.rs`：按 base URL host 识别供应商（DeepSeek → `GET https://api.deepseek.com/user/balance`，解析 `balance_infos[{currency,total_balance,granted_balance,topped_up_balance}]` + `is_available`；StepFun `/v1/accounts`；OpenRouter/硅基流动/Novita/MiMo/88API 等）。要点：① 严格 host 白名单（`codex_url_host_matches_any` 按标签边界匹配，88API 额外要求 HTTPS 且只发往白名单 origin）防止把 Key 发给伪造域名；② 错误通道二分——`Err(String)` = 瞬时传输失败（前端保留上一次成功数据），`Ok(success:false)` = 确定性失败（空 key/未知供应商/401/403/非 2xx/坏 JSON）；③ 401/403 单独标为鉴权失败；④ 同一账号多币种钱包：只要有一个余额为正就隐藏零余额钱包（#8170）；⑤ 15s 超时；⑥ `is_available=false` 不当作 Key 失效（避免零余额显示成过期）。
- **DeepSeek 账号 OAuth（DSH）** `src-tauri/src/services/dsh_account.rs` + `docs/deepseek-harness-integration-zh.md`：浏览器登录采用 PKCE S256（`auth-api/v0/dsh/auth_init|auth_exchange|auth_cancel` + 本机 `127.0.0.1` `/oauth/callback` 回调、state 校验、最长 10 分钟、取消时通知平台）；账号令牌只发往凭据 `issuer`（`https://platform.deepseek.com`），请求头 `x-dsh-auth-token`（无 Bearer 前缀）、不跟随重定向；用 `get_user_summary` 批量取资料与 `normal_wallets`/`bonus_wallets`；HTTP 401 或 `code: 40003` 视为未授权；登录记录写在 `$DSH_HOME/.credentials.yaml` 的 `records[...]`，供应商配置只存 `apiKeyEnv` 引用不存明文 Key。
- **账号/登录管理** `src-tauri/src/commands/auth.rs`、`commands/codex_oauth.rs`、`proxy/providers/codex_oauth_auth/`：统一 `auth_start_login` / `auth_poll_for_account` / `auth_cancel_login` / `auth_get_status` / `auth_set_default_account` / `auth_remove_account` / `auth_logout` 状态机；支持浏览器 Authorization Code + PKCE 本地回调与设备码两种流程；token 刷新、默认账号、订阅额度查询（Codex `wham/usage`）与用量缓存（传输失败保留 last-good）。
- **套餐/额度** `services/coding_plan.rs`、`services/subscription.rs`、`services/session_usage*.rs`：Kimi/智谱/MiniMax/Zenmux/OpenCode/Ollama Cloud/MiMo/火山等订阅额度适配器；本地会话日志用量导入（DeepSeek Harness 会话按字节游标增量读 + zstd 帧、去重账本）。
- **配置/档案** `provider.rs`、`app_config.rs`、`services/config.rs` 等：每个应用的供应商档案 + 原生配置适配（含原子替换、`<文件>.lock`、失败回滚、不一致检测），DeepSeek Harness profile 写入 `cordis.patch.yml` 的 `llm-pi-ai` 节点（OpenAI Chat Completions / OpenAI Responses / Anthropic Messages 三协议）。

**Tea 借鉴（已落地 / 计划）**
1. **已落地** `tea-llm::balance` + `te balance [--json]` + 桌面 Settings「Provider balance」面板：按 host 识别供应商（目前只实现 DeepSeek `/user/balance`），HTTPS + 精确 host 白名单（拒绝 `api.deepseek.com.evil…`、`userinfo@`、http），不跟随重定向，401/403 → 鉴权失败，`transient` 标记区分瞬时传输错误与确定性失败，零余额钱包隐藏（#8170），多币种钱包展示充值/赠金余额；其他供应商诚实返回 `supported:false` 而不是猜测端点。桌面端通过 host 命令 `provider_balance` 调 `te balance --json`，API Key 只留在 CLI 进程环境、不过 IPC。
2. **设计参考（未实现）** `te login <provider>`（官网登录）：若未来支持 DeepSeek 账号/其他 OAuth，按 cc-switch/DSH 的做法——PKCE S256 + 仅 `127.0.0.1` 回环回调 + state 校验 + 超时/取消 + token 只发 issuer + 不跟随重定向 + 凭据与配置分离（配置只存 env/引用）。当前明确不做：Tea 以环境变量 API Key 为唯一认证（`FileConfig` 仍 `deny_unknown_fields` 拒绝 `api_key` 字段），本机离线无法验证任何真实 OAuth 端点。
3. **错误通道**（已借鉴）：`BalanceReport.transient` 区分瞬时/确定性失败，供 UI 决定保留上一次成功结果还是清空显示错误。
4. **凭据引用**（已有约束，继续坚持）：cc-switch 在 DSH 集成里把 Key 放 `.credentials.yaml` 的 refs、配置只存 `apiKeyEnv`；Tea 更严格——Key 只在环境变量中，配置/事件/工具输出经 `redact` 脱敏，shell 子进程用环境变量白名单隔离。

**不抄 / 反模式**
- 40+ 应用/供应商的适配面与 60+ 命令模块、2000+ 行单文件额度适配器：维护与审计成本远超 Tea 范围（用户也明确不需要适配其他模型）；Tea 只保留 DeepSeek API Key 通道（另支持 OpenAI-compatible / Anthropic 协议）。
- 在应用本地文件/同步目标中保存明文 API Key（cc-switch 主档案与 S3/WebDAV 同步）；Tea 保持环境变量 + 脱敏 + 不落盘。
- 在 agent harness 进程内直接跑浏览器 OAuth 并长期持有平台账号令牌：需单独威胁建模（令牌存储、刷新、撤销、重定向），本轮不做。
- 多币种零余额展示、套餐/订阅额度抓取等按供应商网页/内部接口逆向的适配：接口不稳定，Tea 不纳入。

---

## 24. MiniMax Code / Bunny 编排理念审计与 Tea 适配（2026-12-25）

> 来源：用户提供的官方文档 `https://code.minimax.io/docs/bunny/{overview,quick-start,models-and-quota,multi-item-and-long-chats,schedules-and-remote,security-and-faq}.md`（全部 6 页已读）+ 本地参考仓 `minimax-code/`（`packages/agent-tools/src/desktop/local-mavis-bunny.ts`、`local-assignment-tools.ts`、`local-bunny-space-tools.ts`、`local-mavis-commands.ts`、`packages/tui/src/tui/theme/palettes.ts`、`docs/assets/desktop-download-en.png`）。只读参考，不复制代码。

### 24.1 Bunny 的设计理念（提炼）

1. **主聊天控制面 + 三层对象**：Main chat（提需求/审批/看汇报）→ **Item**（长期工作主题：目标、进度、brief、关联项目、Materials；可手动细化且优先级最高）→ **Task**（一次具体执行，独立 session 上下文，完成归档，可暂停/取消/steer/接管）；Materials 收集 Item 的交付物。
2. **并行派发与上下文隔离**：最多 20 个并发 task；每个 task 独立上下文，主聊天可长期存在并压缩旧历史但不丢 Item 进度/偏好/文件；`/new-bunny` 只清聊天。
3. **先验证再汇报**：任务完成后先对照需求检查产出，再整理文件并汇报结论（`assignment_summary` 仅在对照 completion criteria 验证后才记录结论，否则任务停在待复核）。
4. **非对称授权（Smart authorization）**：常规步骤自动，高风险动作必须人工：① 合并代码/推送/发外部消息/部署；② 删除文件/改项目外路径；③ 账号、验证码、密钥、支付永远由人做。四种模式（Follow global / Ask first / Smart authorization / Always authorize）。
5. **模型配对与配额经济学**：主聊天/编排用最强模型（约 10% 用量），执行 task 用快而省模型（70–90%）；Fast/Balanced/Ultimate/Custom 预设 + reasoning effort；**配置改动只影响新派发任务**，运行中任务保持原配置。
6. **本地优先 + 扩展面**：对话/材料/偏好本地存储；项目可绑本地目录或 SSH 远端（继承 AGENTS.md）；插件（Computer Use）、定时任务、IM 远程（微信/飞书/Telegram/Lark）、桌面悬浮岛（待审批/未读）。

### 24.2 适配决定（ADR：取其编排层，守 Tea 可靠性内核）

**适配（Tea 实现）**
- **Items / Tasks / Materials 持久化 + 派发器**（新 crate `tea-orchestrator`）：Item{title, goal, brief, projects}、Task{独立 session、状态 queued/running/waiting_approval/paused/done/failed/cancelled、steps/tool calls/tokens、summary、report{summary, files, verification, risks}}，持久化 `.tea/orchestrator.json`；`dispatch` 自动归入指定 Item / 同名 Item / 默认 Inbox；并发信号量（默认 3，可配）；`cancel`/`pause`/`steer`（运行中排队下一轮，暂停/完成后对同一 session 续跑 resume）；审批通过共享 pending 表按 `approval_response` 应答（`approval_request` 带可选 `task_id`）；Task 完成报告复用 verify gate/独立 verifier/事件日志（files 来自 `file/changed`，verification 来自 `verify/result`，缺验证时 risks 标注）。RPC 新命令 `item_list/item_create/item_update/item_delete/task_list/task_get/task_dispatch/task_cancel/task_pause/task_steer` 与推送 `task_update`/`task_delta`；CLI `te item ...`/`te task ...`（`--wait` 进程内执行）。
- **先验证再汇报**：TaskReport 结构 + 现有 verify gate/verifier/证据链；桌面任务详情展示 report（files/verification/risks）。
- **非对称审批**：Tea 已有 workspace-write 默认对 shell/未知 Ask、不可记忆审批、测试文件写入升级、taint 副作用升级、越界路径拒绝、密钥仅环境变量+脱敏；Bunny 的"账号/密钥/支付永远由人做"与 Tea 一致（不新增代码）。"高风险合并/发布"在 FullAccess 显式授权下不强制拦截，但默认模式已要求审批，文档说明。
- **模型配对/预设**：沿用并明确角色路由（planner/verifier 强模型、执行/总结/子代理快模型）；配置 `preset`（fast/balanced/ultimate/custom）在未显式指定角色模型时补齐（DeepSeek：v4-pro/flash）；"只影响新任务"体现为 Task 创建时快照 model。
- **状态栏/待审批聚合 + 桌面 Items 面板**：参考 MiniMax Code 浅色界面重新设计桌面端（三栏：左侧导航/会话/文件，中间聊天/编辑，右侧 My items + Activity；composer 上方任务状态条；浅色配色 + "Tea" 字母图标），保留所有既有功能（审批、Problems、CodeMirror、Office 预览、Sessions、Settings/Balance）。

**舍弃（不适合 Tea 或当前不做）**
- 20 并发：本地桌面默认 3（可配），且任务共享同一工作区，写任务并发有覆盖风险（文档提示；不实现 worktree/远端隔离）。
- SSH 远端开发机、IM 远程（微信/飞书/Telegram）、Computer Use 插件、云端调度/悬浮岛：需要账号体系/外部服务/常驻云端中继，与 Tea 本地优先、密钥仅环境变量、最小攻击面的姿势冲突。
- 定时任务：暂不做桌面调度器；可用 OS 计划任务调 `te run`/`te task dispatch --wait` 的薄方案（未内置）。
- 运行中任务改模型（仅新任务生效）：符合 Tea 现状（Task 快照 model）。
- LLM 全自动拆任务无护栏：Tea 的 dispatch 由用户/上层显式发起，每条 Task 有独立记录/预算/取消；不做"自动无限派生"。

### 24.3 视觉参考决策

- MiniMax Code 桌面：白/极浅灰侧栏（New task、导航、Projects 树）、居中欢迎标语 + 圆角 composer（+ / Smart authorization / 模型 pill / 浅蓝圆形发送键）、底部建议 chips、蓝色渐变页面背景。
- Bunny workspace：左主聊天（用户蓝气泡、助手浅灰气泡、圆角卡片）+ 右"My items"（item 卡：标题·任务数、目标摘要、task 行带状态/时间）+ composer 上方 task status bar（pending approvals）+ 底部提示。
- Tea 采用浅色空气感配色（canvas `#F7F9FC`、surface `#FFFFFF`、border `#E7ECF3`、primary `#3B9BFF`、success `#16A36A`、warning `#D98A00`、danger `#E5484D`、user bubble `#3B9BFF`、assistant bubble `#F1F4F8`；禁用深蓝/黑底），CodeMirror 换浅色主题；图标改为浅色圆角瓦片 + "Tea" 字母标记（`scripts/make_icon.py` 用 PIL 生成 ICO/PNG/favicon；mint 小圆点点缀）。

---

## 25. stablyai/orca 审计与 Tea 借鉴（2026-12-25）

> 来源：`https://github.com/stablyai/orca`（MIT，HEAD 浅克隆后 47,330 文件、533 MB；只读审计，未编译/运行；审计后移除 `.git` 保留工作树作为参考仓）。关键阅读：`README.md`、`docs/ARCHITECTURE.md`、`src/cli/{session-search,references,orchestration,workspaces}`、`src/shared/{file-review,file-search,text-search,worktree}`、`src/renderer/src/lib/editor/navigation/workspace-symbol-resolver.ts`、`use-quick-open-workspace-symbols.ts`、`src/main/{runtime,daemon,filesystem}`。

### 25.1 Orca 是什么 / 架构要点

- **定位**：Electron 桌面 ADE（"Next-gen IDE for parallel agentic development"），可托管任意 CLI agent（Claude Code/Codex 等），主打并行 worktree、Slack/Linear/GitHub bots、review diff、远程/SSH/云端 VM、手机 App、插件市场、分屏。
- **架构**（`docs/ARCHITECTURE.md`）：核心是 `OrcaRuntimeService`（`src/main/runtime/orca-runtime.ts`）——拥有 projects/workspaces/terminals/agents 并回答一套 RPC；桌面端内嵌 runtime，另有 headless `orcad`（桌面/SSH/WSL 可跑）；CLI、手机、其他机器都是 RPC 客户端（Unix socket / WebSocket / relay）；终端由独立 daemon + Rust `orca-terminal-host`（PTY）持有，跨 app 重启存活；子进程统一走 `@orca/process-host`（输出上限、取消、Windows 参数、杀进程树）；重活放 worker。
- **与 Tea 相关的亮点**：
  1. **Parallel Worktrees**：任务拆到独立 git worktree，多个 agent 并行互不干扰；worktree 可命名/清理/归属（`src/shared/worktree`、`src/cli/workspaces/worktree-*`）。
  2. **Review AI Output / diff 行级批注**：`src/shared/file-review` —— `DiffComment {path, side, line, body, quote, ...}`，scope 分 unstaged/staged/branch，`formatDiffComments` 把行级批注格式化成 Markdown 反馈给 agent。
  3. **Session Search**（`src/cli/session-search` + `shared/ai-vault/search`）：跨历史会话全文搜索（带 cursor、索引状态），CLI `orca search`。
  4. **Quick Open + Workspace Symbols**：`QuickOpen.tsx` / `use-quick-open-workspace-symbols.ts` / `workspace-symbol-resolver.ts` —— 声明关键字预筛（`DECLARATION_KEYWORDS`、`DECLARATION_LINE_HINT` 正则 `\b(keywords|impl)\b|\w+\(...\)\s*\{` 先定位候选行）+ tree-sitter 精确解析 + 有界并发读取 + 结果打分；覆盖文件/符号/工作区/标签"Jump Anywhere"。
  5. **文件系统 watcher**（`src/main/filesystem/directory-entry-watch.ts`、parcel watcher 子进程）与 **text-search**（ripgrep、结果传输预算 `search-result-transport-budget.ts`、匹配高亮范围）。
  6. **Agents 侧经验**：`SOUL.md`/`MEMORY.md` 纯 Markdown 可编辑；`skills/` 含 `orca-cli`、`orchestration`、`orca-plugin-authoring` 等自描述技能；插件清单/host API/主题 token（`docs/reference/plugin-*.md`）。

### 25.2 适配决定（ADR）

**借鉴并实现**
- **Task 级 git worktree 隔离**：`tea-orchestrator` 的 Task 新增 `isolate`（默认自动：workspace 是带 HEAD 的 git 仓库即启用，可 `--no-isolate`）与 `worktree{path, branch}`；每个隔离任务在 `.tea/worktrees/<task_id>`、分支 `tea/<task_id>` 上运行独立 Runner/policy cwd；保留 worktree 供审查；`task cleanup`（`git worktree remove` + 可选删分支）、`task diff`；RPC `task_dispatch.isolate`、`task_cleanup`、`task_diff`。解决第六轮"并发任务共享 workspace"遗留局限。
- **Diff 行级 review notes → 发回 agent**：Tauri host `git_diff`（working/staged/branch，解析 unified diff 为文件/hunk/行）；UI 新增 Changes 视图（+/− 行着色、行号、文件卡片、scope 切换）、点击行添加批注（path/side/line/quote/body）、"Send review notes to agent" 按 Orca `formatDiffComments` 风格生成 Markdown 注入 composer；支持查看任务 worktree diff。
- **Session 搜索**：`tea-workspace::sessions::search_sessions` 扫描 `.tea/sessions/*/events.jsonl` 的 user/assistant/tool 文本；CLI `te sessions search`、host `sessions_search`、UI Search 侧栏 Sessions 标签。
- **符号索引 + Quick Open 符号**：`tea-workspace::symbols` 参考 Orca"声明关键字预筛 + 有界读取 + 打分"思路；**第九轮升级为 tree-sitter 0.27.3 精确 AST 提取**（`symbols_ts.rs`：Rust/Python/JS·JSX/TS·TSX/C/C++/Go，`container` 归属、注释/字符串零误报、字符列、坏语法容错；Java/C#/Ruby/PHP 保留正则回退）；CLI `te search symbols`、host `search_symbols`、UI Quick Open `@`/`Ctrl+Shift+O`。
- **文件 watcher 增量索引**：`notify` 递归监听 + 250ms 防抖，`FileIndex::apply_changes` 增量增删改，`SharedIndex` 5s TTL 兜底；host 启动 watcher。
- **DAP 调试器**：`tea-dap`（Content-Length 帧 DAP 客户端、adapter 推断 Python→`debugpy`/C·Rust→`lldb-dap`、`is_native_binary` ELF/Mach-O/PE 识别、lldb-dap `(type) $N = value` 归一化、Ubuntu `lldb-dap-18` 与 `/usr/lib/llvm-*/bin` 查找）、`tea-fake-dap` 测试桩、**真实 debugpy（Windows）与真实 lldb-dap（WSL lldb-18 + gcc 13）集成测试**、CLI `te debug`、`debug` 工具（launch/break/continue/next/step/stack/locals/eval/terminate）接入 `default_registry`，受 policy 审批约束；**第九轮桌面 UI Debug 面板**（`DebugView.tsx` + host `debug_launch`/`debug_action`/`debug_state`，安装版 CDP 用真实 debugpy 走通）。

**舍弃（不适合当前 Tea / 成本过高）**
- Relay/云端 VM/SSH 远程开发机、手机 App、Slack/Linear/Jira/GitHub bot 集成、automations/schedules、computer use、移动模拟器、design mode、语音听写、账号/用量切换、插件市场托管与 declarative UI 框架、完整分屏/多窗口/tab 拖拽、多 agent 编排的 federation/peer-mail。
- 不复制 Orca 代码（其依赖 Electron/Monaco/React 生态与 Node 侧部署，Tea 为 Rust 本地单机 + Tauri）；仅借鉴交互与数据结构思路。

### 25.3 局限（如实）

- DAP 真实端到端覆盖 Python/debugpy 1.8.23（Windows）与 C/lldb-dap（WSL Ubuntu 24.04 lldb-18）；Rust 产物的 lldb-dap、macOS lldb 未单独实测；桌面端 Debug 面板已接入（单会话、断点仅 Launch 时设置、变量只展开一层、无 gutter 断点/F5 快捷键）；CLI/TUI 无面板。
- 符号索引：Rust/Python/JS/JSX/TS/TSX/C/C++/Go 为 tree-sitter 精确 AST；Java/C#/Ruby/PHP 与未知语言仍为正则启发式（可能漏/误报）；各语言作用域边界见 `RELEASE.md` §6。
- watcher 依赖 `notify` 平台后端；测试用轮询等待（删文件/新增文件可见）；`SharedIndex` 仍保留 TTL 重扫兜底。
- worktree 隔离要求 git 仓库有 HEAD；hooks 仍在主 workspace 执行；worktree 不自动合并/删除。
- diff 为 `git diff` 跟踪文件（未含未跟踪新文件）；大 diff 截断。
- 第十轮局限：确定性自动验证只覆盖有可识别项目文件（Cargo.toml/pyproject/CMakeLists/Makefile）的工作区，无可验证项目时跳过；每轮 ≤2 次自动验证；LLM verifier 仍默认关（确定性层默认开）。taint 注入检测仍是启发式（14 条英文短语 + bidi/标签字符/零宽/base64 信号，不覆盖同义改写/多语言/其他编码），`te taint clear` 只在下一次 resume/run 生效。Windows lowbox 只是写牢笼（读/网络不受限、opt-in、工作区内含 `.git` 可写、首次 `icacls /T` 有一次性成本，需 `te` 可执行文件提供 `__sandbox-exec`）。MCP 环境白名单只防环境变量密钥直接注入（子进程仍同用户、可读磁盘文件）。A/B 新 4 任务与配对统计（McNemar/bootstrap CI）小样本、同任务重复相关，不作通用优越性证明。第十一轮：桌面终端不是 PTY（行式 stdin/stdout 管道，无 ANSI/全屏 TUI/Ctrl+C/resize，仅 Windows host，不经策略沙箱，关闭面板不停止 shell，250ms 轮询）；Debug 多会话为 host 内存态、条件断点无 hitCondition/logpoint/列断点、`<textarea>` 回退无 gutter、真实适配器对 false 条件的跳过未做端到端对照。

---

## 26. microsoft/FreeHand 审计与 Tea 借鉴（2026-12-26）

> 来源：`https://github.com/microsoft/FreeHand`（MIT，Microsoft；本地克隆于 `d:/My agent/FreeHand`，`51617ce` / 2026-12-26，v0.2.0 Preview；只读审计，未编译/运行；克隆体积 ~34 MB，位于 Tea 仓库之外）。论文：arXiv 2612.02442 *Freehand: The Bitter Lesson Comes to Agent Harnesses*。关键阅读：`README.md`、`AGENTS.md`、`CHANGELOG.md`、`docs/usage.md`、`docs/config.md`、`src/freehand/prompt.md`、`src/freehand/runtime/agent.py`（2,228 行）、`runtime/compaction.py`、`runtime/meter.py`、`runtime/snapshots.py`、`questions.py`、`export.py`（570 行）、`mcp.py`（589 行）、`acp.py`（460 行）、`hooks.py`、`modelmetadata.py`、`daemon.py`、`gitflow.py`、`workbench.py`、`connections.py`、`suggestions.py`、`limits.py`。

### 26.1 FreeHand 的核心理念（"留给模型自己决定"）

- **一句话**：*give the model a shell, its own memory, and a meter, and let it decide everything else*（给模型一个 shell、它自己的记忆、一个计量表，其余全部交给模型）。
- **系统提示词极简**：`src/freehand/prompt.md` 只有 ~7 行 / 202 词（~0.35K tokens）——纯描述性运行时说明，没有规则、工作流、提醒；强调 "You can edit it to remove, shorten or reorganize anything"。
- **唯一工具 `bash`**：命令超时由模型自己设（`timeout_s` 1..86400，`tool_bash`），长任务用 `nohup` + 日志文件后台跑；没有规划模式、todo、子代理、审批弹窗、自动压缩开关等"预置装置"。
- **模型自管上下文（editable transcript）**：提示词给出 `transcript.json` 路径；框架每轮把对话写入该文件，模型可直接编辑文件来删除/压缩/重组自己的上下文；框架用 sha 校验检测改动（`save_transcript` / `load_transcript_if_edited` / `sync`），在调用前/回合中/回合间采纳；非法编辑回退到 `transcript.last_good.json` 并保留新消息。
- **计量表（meter）**：每轮结束后框架在上下文末尾追加一行：轮次、当前上下文大小、累计 tokens、费用、耗时（`run_turn` 末尾 `self.append_note(self.status_line())`）。
- **自动压缩只是可选项**：固定阈值压缩（`runtime/compaction.py`，改编自 pi）默认关闭；开启后按固定阈值触发，另有一次"上下文塞不下时"的兜底摘要。
- **每轮文件快照 / `/undo`**：`snapshots.py`（~870 行）用私有 git 仓 `~/.freehand/snapshots/` 记录每轮工作区变化（尊重 .gitignore、忽略 >1MB / node_modules 等），支持逐轮撤销。

### 26.2 完整但"面向人"的外围能力（harness 不替模型做决定，但产品体验完整）

- **`request_user_input` 工具**：一次最多 3 个问题，默认非阻塞（`wait:true` 可选），回答作为 steering 消息注入；仅 terminal/browser/desktop。
- **会话内切换模型/连接**：多 connection 模型选择器（#234/#1038），运行中的对话里可切模型/连接，切换请求排队到下一个回合前生效（#997）。
- **模型目录与价格**：`model-metadata.json`（~1.4 MB）+ `freehand models --sync` + 每日后台刷新；终端 `/model` 显示输入 / 缓存读 / 缓存写 / 输出价格（#1061）。
- **HTML 导出 `/export`**：`export.py` 生成单文件、离线、自包含的会话页面；本地链接只保留文字（不生成 `file://`/相对 href）。
- **MCP 不变成模型工具**：模型在 bash 里用 `freehand mcp tools/call <server> <tool>` 调 MCP（`mcp.py`），工具列表始终只有 `bash`。
- **ACP v1 server**：`acp.py`（JSON-RPC over stdio），接入编辑器等本地客户端；headless `-p --json`；Harbor 评测适配器。
- **Hooks**：`pre_bash/post_bash/post_turn/on_session_end`（`hooks.py`）。
- **Skills**：`~/.agents/skills/`、`~/.freehand/skills/`、项目 `.agents/skills/`、`.freehand/skills/`；指令文件 `AGENTS.md` 优先于 `CLAUDE.md`（含 `instruction_fallbacks`）。
- **Anthropic 缓存保活**：长命令执行期间每 240s 刷新一次 prompt cache（`_wait_command`/`_refresh_cache`）。
- **桌面/Web/守护进程**：`freehand web` + Electron 桌面端，经后台 daemon（`daemon.py`）与 workbench/gitflow（`gitflow.py`：一键 commit/push/PR、每对话一个 worktree）；附件/图片（≤8 张、≤20MB）、建议、更新检查、跨进程会话 advisory lock。
- **论文结果（如实引用）**：在 5 个基准 × 11 个设置（GPT-6-astra、Claude Opus 5.5、Gemini 4 Carbon）上 FreeHand 得分最高、成本最低，对第一方 harness 平均 +5.1 分 / -45% 成本；**但在较弱模型上顺序反转**（Terminal-Bench 4：Codex 34.9% vs 29.2% GPT-6 Sol；Claude Code 41.6% vs 34.9% Sonnet 5.5；DeepSeek Harness 28.9% vs 23.8% V4.1 Flash）——README 明确写 "Freehand is built for frontier models; with a smaller model, that model's first-party harness may serve you better."

### 26.3 与 Tea 的关系（同题不同解）

| 维度 | FreeHand | Tea | 判断 |
|---|---|---|---|
| 目标模型 | 前沿模型（越少脚手架越强） | Rust/Python/C/C++ + Office，**显式补偿 DeepSeek 等较弱模型的缺陷** | 根本约束不同：FreeHand 自己承认弱模型会退化，所以 Tea **不能**照搬"只给一个 bash、去掉规划/验证/审批" |
| 上下文管理 | 模型直接编辑 `transcript.json` 文件（整段文本可改） | append-only 事件日志 + `derive_messages` 投影 | Tea 的日志是审计/恢复/回放的事实源；借鉴时改为结构化 `context` 工具（view/drop/replace），由内核校验并落 `context/edit` + `context/snapshot{reason:"model"}`，保留"可恢复、可审计"的约束 |
| 安全 | 无审批、无沙箱、无 taint（模型自由执行 bash） | 审批弹窗 + policy 规则 + 只读/工作区写/全权模式 + read-before-edit 账本 + taint 升级 + 校验门禁 + 确定性验证/独立 verifier | 保留 Tea 的安全层；FreeHand 的"不打断模型"体验可在 `full-access` + 规则里获得 |
| 工具面 | 1 个 `bash`（含模型自定义 timeout、nohup 后台） | 20+ 专用工具 + MCP 动态注册 | 专用工具为弱模型降低"写对 shell 命令"的门槛；保留 |
| 模型切换 | 对话内切模型/连接（排队生效）+ 价格/上下文显示 | 本轮借鉴：ModelPicker 显示参考价 + 上下文窗口；"应用到此会话"（以同一 session id 重启 sidecar 恢复）+ "新建对话"；回合运行中拒绝切换 | 实现路径不同（Tea 侧重启进程 + 日志恢复；FreeHand 是 daemon 内排队），语义等价 |
| 导出 | `/export` 单文件 HTML，本地链接只留文字 | 本轮借鉴：`te sessions export <session> [--out] [--json]`，自包含无脚本、全量转义、仅 http(s) 链接成 `<a>` | 已实现 |
| MCP | 只能经 bash CLI 调 | 原生 MCP client（工具注册进模型工具表）+ 审批/taint | 各有取舍：Tea 文档/Office/结构化参数更受益于原生工具；FreeHand 少占上下文 |
| 撤销 | 每轮 git 快照 `/undo` | `revert` 工具 + 文件账本 + 事件日志；无逐轮快照 | 评估后暂缓（Tea 已有 revert；逐轮快照可作后续） |
| 用户提问 | `request_user_input` 工具（非阻塞，最多 3 问） | 审批弹窗已有；无通用提问工具 | 评估后暂缓（需 UI 交互流程，列入后续候选） |
| ACP / Harbor | 有 | 无（headless `-p`/`--json` 等价于 `te run --json`；有 `te ab` 评测） | 暂不需要 |
| Hooks / Skills / 指令文件 | 有 | 已有 hooks、skills、AGENTS.md/CLAUDE.md 回退 | 等价，无需改 |

### 26.4 第十六轮实际借鉴并落地的三项

1. **模型自管上下文：`context` 工具**（借鉴 editable transcript + meter 思路，但不开放原始文件编辑）
   - `crates/tea-tools/src/context.rs`：`ContextView::build(visible, context_window, token_fn, note)` 把模型可见消息编号（1-based）、分类（`text` / `reasoning` / `tool_call` / `tool_result` / `mixed`）、估算 tokens 与一字符数预览；**当前回合受保护**（最后一条 assistant 消息及其之后 `protected_from..` 不可编辑）；`render_context_view` 输出表头（消息数、估算 tokens、上下文窗口/剩余/占用百分比）、逐条 `#i role kind ~tokens preview [protected]` 与编辑说明；`validate_context_edit(view, from, to, replacement)` 校验：范围合法、不碰受保护区间、工具调用消息与其 tool-result 消息必须同一范围一起编辑且 call id 配对、drop 后至少保留一条用户指令（否则要求 replace）、summary 非空且 ≤4000 字符；`ContextOp::{Drop,Replace}`（serde `action` 标签）；`ContextTool`（名称 `context`，`action=view|drop|replace`，`read_only:true, parallel_safe:false, irreversible:false`），`ctx.context_state`/`ctx.context_ops` 在非 agent 循环里为 `None` 时报错；每步最多排队一个编辑。
   - `crates/tea-core/src/kernel.rs`：`ToolCtx` 新增 `context_state: Option<Arc<Mutex<ContextView>>>`、`context_ops: Option<Arc<Mutex<Vec<ContextOp>>>>`（`ToolCtx::new` 默认 `None`）；`default_registry` 注册 `ContextTool`；`evaluate_call_base` 对 `"context"` 直接 Allow（纯内存操作，无文件/shell/网络；在只读模式下也可用）；每个模型步骤用 `context_view_for(&messages, cfg.context_window)` 构建当步视图并挂到 `ToolCtx`；工具结果入历史后，内核取出排队操作、**再用当前历史重新校验一次**，`drop` 删除消息范围、`replace` 用 `Message::user("[context edit] <summary>")` 替换，估算前后 tokens 节省；随后 emit `context/edit{action,from,to,messages,summary_chars?,tokens_before_est,tokens_after_est,tokens_saved_est,source:"model",call_id}` 与 `context/snapshot{messages,reason:"model"}`——`tea-session::derive_messages` 已识别 `context/snapshot`，因此**编辑后的上下文跨 resume/fork 持久**；`SYSTEM_PROMPT` 末尾新增一句提示模型在上下文杂乱时使用 `context` 工具（约 25 词，仍保持短提示）。
   - 测试：`tea-tools` 单测 3 个（编号/受保护区间、配对与边界校验、drop 必须留用户指令且 replace 允许摘要）；`tea-core` 新增 5 个（注册表含 `context`；`view` 列出消息与受保护区且不产生编辑；`drop` 后下一次模型调用不再包含被删工具结果、`context/edit` + `context/snapshot{reason:"model"}` 落盘且 `derive_messages` 回放一致；受保护范围被拒且历史不变；`replace` 插入摘要并替换旧消息）。
   - 桌面：`apps/desktop/dist/js/store.js` 新增 `context/edit` 通知（"Context edited by model"：`#a–#b (n message(s)) dropped · ~s tokens saved` / `replaced by a k-char summary`），`tests/store.test.mjs` 新增 1 个断言。
2. **会话导出为单文件 HTML**：`crates/tea-cli/src/export.rs`（新增 `mod export;`）；CLI `te sessions export <session> [--out <file>] [--json]`（默认输出 `.tea/exports/<session>.html`）；`render_session_html(session_id, events)` 生成完全自包含页面（内联 CSS、无 `<script>`、无外部请求、支持 `prefers-color-scheme: dark` 与打印）；头部元信息（session、模型·厂商、工作区、起止时间、事件/回合/工具调用数、token 合计与缓存）；时间线：用户消息、assistant（reasoning 折叠 `<details>`、markdown 文本）、工具卡片（名称/状态徽标/退出码/耗时/参数 JSON/结果预览/变更路径，未完成的调用补 "no result" 卡片）、Plan、Verify 卡、回合结束分隔线、`context/compacted`、`context/edit`、子代理开始/结束、错误卡；轻量 markdown 渲染（围栏代码块、标题、列表、引用、分隔线、行内代码/粗体）；**全部内容 HTML 转义**，`[text](url)` 仅 `http(s)://` 生成 `target="_blank" rel="noopener noreferrer"` 锚点，本地路径与其他 scheme 只保留文字；单元测试 6 个（转义/危险链接、块级 markdown、完整会话导出断言、未完成调用与本地链接、文件名清洗、状态字符串）；`release-check.sh` 的 CLI 冒烟新增 `sessions export` 校验（生成文件、`<!doctype html>`、包含导出标题、不含 `<script>`）。
3. **模型选择器：参考价 + 上下文窗口 + 会话内切换模型**（借鉴 #1061 价格显示与 #1038 会话内换模型）：
   - `frontend-src/src/pricing.ts`：`ModelPricing.contextWindow?`（deepseek-flash 128000、deepseek-v4-pro 128000、mock-agent 32000）、`contextWindowFor(model)`、`fmtTokensShort(n)`。
   - `Composer.tsx` ModelPicker：新增 `.mp-price` 行（`data-model-price`：`Price / 1M tokens (CNY): in ¥… · cache read ¥… · cache write ¥… · out ¥…`，未知模型不显示）+ `data-model-context`（`Context window: 128k`）；当所选与当前会话不同时，原提示改为 `Current session uses {active}.` 并提供两个按钮：**`Apply to this session`**（`data-action="model-apply-session"`）与 `New chat`（`data-action="model-new-chat"`）。
   - `controller.ts`：新增 `applyModelToSession()`——未连接/无会话时 toast 提示；`app.busy` 时提示 "Wait for the current turn to finish before switching the model." 并拒绝；否则 `startSession({ resume: sid })` 以**同一 session id** 重启 sidecar（新 provider/model 生效，日志恢复历史，`get_state` 返回新 `model`/`provider`），成功后 toast `Switched to {model} in this session`。
   - 样式：`dist/styles.css` 末尾 `round 16` 段（`.mp-price/.mp-ctx/.mp-note-actions`，`.mp-note` 改用主题变量 `--warning/--warning-soft` 以适配五套主题）。
   - i18n：6 份词典各 760 条（旧键 `Current session uses {active}. Changes apply to a new session.` 替换为 `Current session uses {active}.`，新增 5 键：价格行、`Apply to this session`、`Switched to {model} in this session`、等待回合提示、先开始会话提示；校验：字面 `t()` 键 0 缺失、占位符多重集一致）。

### 26.5 未照搬（如实说明理由）

- **只保留一个 bash 工具 / 极简提示词 / 取消规划、todo、子代理、审批、自动压缩**：FreeHand 自己的数据表明该路线对弱模型反而变差（GPT-6 Sol、Sonnet 5.5、DeepSeek V4.1 Flash 上第一方 harness 更高分），而 Tea 的核心差异化正是补偿 DeepSeek 等模型的缺陷（规划预处理、read-before-edit 账本、审批、taint、verify 门禁、确定性自动验证 + 独立 verifier、Office 工具）。因此只吸收"模型可以管理自己的上下文"这一条，并以结构化、可校验、可审计的方式实现。
- **直接编辑 `transcript.json` 文件**：开放原始文本编辑会破坏 Tea 的事件日志投影（`derive_messages`）与工具调用配对不变量，也会绕过日志审计；改为 `context` 工具 + 内核校验 + `context/snapshot` 快照。
- **去掉审批/沙箱/taint**：与 Tea 安全模型冲突；需要"不打断"体验时可用 `full-access` 策略与规则配置。
- **MCP 只经 bash CLI 调用**：Tea 已有原生 MCP 客户端与动态工具注册（含审批/taint 处理），保留。
- **`request_user_input` 问答工具、逐轮 git 快照 `/undo`、ACP server、Harbor 适配器、model-metadata 自动同步**：本轮未做。前两者列为后续候选（`request_user_input` 需桌面/TUI 的新交互；逐轮快照需权衡快照开销与 `revert` 工具重叠）；ACP/Harbor 暂无需求；价格表继续使用 `pricing.ts` 的小型手工参考价表（规模小、透明、可改）。
- **局限**：`context` 工具只能编辑"模型可见的消息范围"，不能改系统提示词；当前回合始终受保护；每步最多一个编辑；节省 tokens 为估算值；被删消息仍留在事件日志中（`context/snapshot` 仅改变投影）；`replace` 摘要以 user 消息 `[context edit] …` 注入；模型是否善用该工具取决于模型能力（弱模型可能不用或用错，工具会返回可读错误）；`sessions export` 为静态页面，不含子代理子日志与二进制附件；`Apply to this session` 通过重启 sidecar 恢复同一会话实现——历史与事件日志保留，但旧进程内的内存态（后台 shell jobs、调试会话、todo 运行时对象）不保留，运行中的回合必须先结束（UI 会拒绝）；浏览器 mock 下恢复只演示固定种子历史（真实 sidecar 恢复完整日志）。


## 27. 第二十一~二十二轮：跨平台自绘标题栏 + 纯 Rust 桌面端重写（2026-12-27）

- **需求变更**：用户要求不用 Windows 原生标题栏系统设置（DWM caption 等，第二十轮方案作废）、标题栏像 VS Code 那样自绘并跨平台；**桌面端全部改用 Rust 重写，不保留任何其它语言代码**；性能 / 内存要优于 Tauri+WebView；界面边距与圆角统一；设置改为左侧分类栏；终端 dock 放右侧栏；窗口按工作区居中不沉到任务栏下、四角圆角、使用应用图标；不置顶 / 不抢前台 / 不占用系统鼠标；每次新需求同步更新 `TEA-PLAN.md`。
- **删除**：`apps/desktop/`（React/TS/JS/CSS/HTML + Tauri host + node 测试）整体移除；`window_theme.rs` / `set_window_theme` 及前端调用全部删除。
- **新增**：`crates/tea-host`（共享宿主：fsops / office_view / providers / sidecar，11 tests）、`crates/tea-native`（eframe 0.33 / egui + glow 原生 UI，12 tests 含无头 UI 流程 `ui_tests.rs`，`i18n/*.json` 7 语言，系统字体探测）。模块：app / state / theme / i18n / icons / fonts / platform / rpc / diff / settings / ui{mod,titlebar,sidebar,chat,editor,right,settings,quick,overlays}。
- **跨平台做法**：标题栏与窗口控制由 egui 自绘；移动 / 最大化 / 缩放走 `ViewportCommand`；macOS 用原生红绿灯 + overlay；初始放置用 Windows `SPI_GETWORKAREA` + `GetDpiForSystem`（其它平台回退居中）；圆角在 Windows 11 用 `DWMWA_WINDOW_CORNER_PREFERENCE=ROUND`（其余由系统 / 窗口管理器决定；尝试过透明窗口自绘圆角，Windows+glow 下透明区呈黑色，回退）。无 `SetForegroundWindow` / 输入模拟：UI 验证改为无头 egui 事件 + 只读像素采样 + `PostMessage(WM_CLOSE)`。
- **实测（Windows 11 / 1920×1080 @125%，release）**：启动到窗口可见 536 ms（旧 Tauri 1801 ms）；空闲工作集 189.7 MB / 私有 244.2 MB / 1 进程 22 线程（旧 Tauri 392.5 MB / 251 MB / 7 进程）；exe 25.4 MB（旧 38.1 MB）；窗口 135,71–1786,949 在工作区内；WM_GETICON 非 0；圆角偏好=2；workspace 418 tests 通过（含 tea-host 11 / tea-native 12）。
- **修复**：标签页文本与脏点/关闭按钮重叠；编辑器滚动区遮住保存按钮；终端无重绘；设置 hub → 左侧分类栏；韩文字体回退；小尺寸 / 终端 dock 下 Composer 负尺寸 panic；Quick Open 符号搜索覆盖文件结果的 bug；resumed 提示误报；toast 自动消失。
- **局限**：Debug（DAP）面板与语法高亮未移植；Linux/macOS 未真机验证；Windows 10 直角；NSIS 安装包尚未为 `tea-native.exe` 重新打包。

### 27.1 第二十二~二十三轮补充：仓库去脚本化、`tea-xtask`、原生端补齐（2026-12-27）

- **仓库只剩 Rust**：删除 `fixtures/python-app`、`fixtures/cpp-app` 与 `scripts/` 下全部 shell / PowerShell / Python 文件；新增 `crates/tea-xtask`（`cargo xtask`，`.cargo/config.toml` 配置别名）：
  - `release-check`：workspace 测试 → `tea-eval` → 构建 CLI + 冒烟（mock run / doctor / piped TUI / sessions export 无 `<script>` / `ab --provider mock --json` 字段校验 / 无 key 退出码 2）→ `tea-native` 测试 → `RELEASE CHECK PASSED`；
  - `package-installer`：release 构建 + 暂存（`tea-native.exe`、`te.exe`、`tea.ico`）+ 内嵌 NSIS 模板（UTF-8 BOM，`MUI_ICON`/`MUI_UNICON` = 绿色 Tea 图标，注册表布局兼容旧安装）→ `release/Tea_0.1.0_x64-setup.exe` + 三行 `SHA256SUMS.txt`；
  - `weak-proxy [port]`：Rust 版弱模型工具调用格式修复代理（替代 `weak-model-proxy.py`，4 个测试）；
  - `make-icon`：`ab_glyph` + `image` 渲染绿色圆角渐变瓦片 + 手写体 "Tea"，输出 `icon.png` / `icon-128.png` / `icon-32.png` / 手写 ICO（256/128/64/48/32/16）。
- **原生端构建**：`build.rs` 用 `windres` 把 `tea.rc`（`1 ICON "icons/icon.ico"`）链接进 exe；`.cargo/config.toml` 固定 `target-dir` 与 `xtask` 别名。
- **第二十三轮（按 TEA-REQUIREMENTS.md 补齐）**：
  - 原生 Debug（DAP）面板（`debug.rs` 调试工作线程 + `ui/debug.rs` 面板 + 编辑器 gutter 断点 + F5/Shift+F5/F10/F11/Shift+F11 + 条件断点编辑 + 多会话 + 断点实时同步 + Watch 持久化/停下自动求值）；
  - 语法高亮（`syntax.rs`）、模型参考价与回答用量脚注（`pricing.rs` / `answer_stats`）、上下文分类弹层、子代理 chip 弹层（tokens / 只读）、活动任务 chip、会话行 `⋯` 菜单、终端「在编辑器标签页打开」、可折叠并记忆（设置卡片 / 会话列表/设置栏状态摘要）、首次启动跟随系统语言；
  - 内核：`skill` 工具查全局与插件技能、TUI 挂 LSP 诊断、条件断点 + hitCondition + logMessage（dap / `debug` 工具 / CLI）、Anthropic 官方端点 `cache_control` 断点（中继默认关闭）、A/B 报告成本估算；
  - 验证：`cargo xtask release-check` → workspace **436**、eval **21/21**、`tea-native` **20**、`RELEASE CHECK PASSED`。
- **如实局限**：原生界面断点只编辑 `condition`（hitCondition/logMessage 在工具与 CLI）；变量只展开一层；无独立列断点视图；Linux/macOS 未真机验证。

### 27.2 第二十四轮：图标快捷方式修复 + 标题栏自适应菜单栏 + Goose 式单列侧栏（2026-12-27）

- **图标仍未变绿的真因**：新版 exe / 安装器图标已是绿色手写体 Tea，但旧 Tauri 安装留下的桌面快捷方式与 `Programs\Tea.lnk` 仍指向 `tea-desktop.exe`（旧蓝白图标）。NSIS 模板现在安装时清理旧 exe / WebView2Loader / 旧快捷方式、写入 `MainBinaryName`、重建指向 `tea-native.exe` + `tea.ico` 的桌面与开始菜单快捷方式，卸载时删除桌面快捷方式。
- **标题栏菜单栏**（`src/ui/menu.rs`）：参考 VS Code 顶部但按 Tea 功能设计：文件 / 编辑 / 查看 / 转到 / 运行 / 终端 / 帮助 + `…` 溢出；菜单状态机（打开、悬停切换、Esc、外部点击、选中执行）；Edit 菜单不抢文本焦点（`last_text_focus` 恢复 + 下一帧注入按键 / `ViewportCommand::RequestCut|Copy|Paste`）。
- **Goose 式单列侧栏**：移除活动栏（`RAIL_W`），侧栏 = 折叠按钮 + 新对话（高亮）+ 图标文字导航（搜索/更改/文件/调试/技能/提示词/插件）+ 对话会话区 + 底部设置/本地指示；工具视图位于导航下方、会话列表仍在其下。
- **修复**：Search 面板迟到响应不再写入 Quick Open 状态。
- **验证**：`cargo xtask release-check` → workspace **438**、eval 21/21、`tea-native` **22**、`RELEASE CHECK PASSED`。

### 27.3 第二十五轮：UI 打磨 + 安装器美化（2026-12-27）

- **标题栏**：移除照抄 VS Code 的菜单栏（`ui/menu.rs`、菜单状态与延迟按键注入全部删除）；标题栏只放品牌、新建对话（主操作）、命令中心、布局开关、窗口控制；视图/设置/模型/工作区/上下文/编辑/调试各有归属，不重复。
- **侧栏**：工具视图全高；`对话` 固定在底部（收起为底部栏，展开占 32%/100–200px），打开工具视图自动收起；默认宽 240；按像素截断修复行内重叠。
- **统一搜索**：单搜索框 + 四路并发（文件/符号/内容/会话）+ 分层排序（精确>前缀>包含>路径>模糊；符号按名称长度）；分组展示并带数量与折叠提示；排序函数有单测。
- **弹层**：四个输入框弹层改为底边 pivot 锚定触发控件并窗口内钳制。
- **终端**：同一 shell 的两种形态重做（全宽控制台页 / 紧凑 dock）；工具栏、错误条、空状态分离，不再重叠；本地化无工作区提示与 tab 标题；去除 `\\?\` 路径前缀。
- **主题/设置/控件一致性**：主题纯色卡片（无圆圈）；上下文窗口提示修正；`text_field` 统一输入框高度/字体；底栏高度统一 24px。
- **安装器美化**：`crates/tea-xtask/src/installer_art.rs`（Rust 生成 2x BMP 头图与欢迎侧栏）；NSIS MUI2 绿色主题 + 本地化欢迎/完成页 + Run/链接 + DPI 清单 + 版本信息。
- **验证**：`cargo xtask release-check` → workspace 440、eval 21/21、native 22、xtask 8；`package-installer` + 安装器页面/静默冒烟 + 截图核对。

### 27.4 第二十六轮：标题栏内嵌全局搜索 + 左侧扩展中心 + 右侧默认调试 + 提示词进设置（2026-12-27）

- **信息架构再平衡**（用户："把文件搜索这种移到标题栏，左边 CS 插件，右边侧边栏是调试；提示词放到设置；新建对话放在对话历史旁边的加号"）：按"常用即近"重排三栏——标题栏只留品牌 + 全局搜索 + 布局开关 + 窗口按钮；左侧 = `技能 / 插件 / 文件 / 更改` 标签（扩展中心）+ 底部对话历史；右侧 = `调试 / Items / Activity`（默认调试，默认打开）；提示词归入设置；新建对话 = 对话历史标题旁 `+`。
- **标题栏搜索**：`ui/titlebar.rs` 内嵌 `TextEdit` + `ui/title_search.rs` 下拉；四路并发（文件/符号/内容/会话）共用 seq；分组按优先级 文件(8) → 符号(5) → 内容(5) → 会话(3)；键盘 ↑/↓/Enter/Esc；`Ctrl+P` / `Ctrl+Shift+F` / `Ctrl+Shift+O` 聚焦。删除 Quick Open（`ui/quick.rs`、`QuickState`、`CliResult::QuickSearch`）。
- **egui 布局陷阱（已修）**：`Area` 尺寸取上一帧内容高度，其中的 `ScrollArea`（竖直 auto_shrink）可用高度被上一帧死锁 → 后到的结果分组（内容/会话）永远被裁掉；在 ScrollArea 后按 `content_size.y.min(420)` 补齐并请求重绘，无头测试断言下拉高度与命中列表。
- **状态迁移**：`LeftView`（`left_view` 持久化）、`RightTab::Debug` 默认、`UiSettings { left_view, layout_version: 2 }`，`layout_version < 2` 一次性迁移为右栏打开 + 300px 宽。
- **验证**：`cargo xtask release-check` → workspace 440、eval 21/21、native 22、xtask 8、`RELEASE CHECK PASSED`；debug 截图核对（主界面 / 搜索下拉 文件+内容 / 文件标签 / 设置→提示词）；i18n 6 份词典各 929 键。

### 27.5 第二十七轮：VS Code 式活动栏 + 统一 28px 单行输入框（2026-12-27）

- **信息架构再调整**（用户：调试面板"框和字体大小的比例就不合适"；左侧栏"应该是一部分在第三张图这个图标旁边，一部分在侧边栏" → 贴 VS Code 活动栏截图"我本质上是要你模仿这种形式"）：把左侧视图的横向文字标签换成**活动栏**（46px 常驻圆角卡片，位于标题栏 Tea 品牌图标正下方同一列，侧边栏折叠后仍保留，窄窗也保留）：4 个图标 技能（新画学士帽）/ 插件 / 文件 / 更改；当前视图高亮，点击当前图标折叠侧边栏（VS Code 活动栏习惯）；侧边栏头部只留「当前视图标题 + 刷新」，内容与底部对话历史不变。
- **控件一致性**：`ui::text_field`（28px 高 = 12.5/12px 字 + 8×5 内边距）成为全应用单行输入框唯一实现；`ui::button_width`（文字宽 + 2×button_padding + 2×描边）+ `ui::FIELD_PAD_X` 做行宽分配（egui TextEdit 外宽 = desired_width + margin.x，首版误当内宽导致行溢出 32px，已修）。调试面板（程序/参数/适配器、断点 path/line/条件、条件编辑、求值、监视）、模型弹层、工作区路径、Items 搜索、Item/提示词标题全部统一；`Icon::Skills` 从星光改为学士帽（对齐既有需求）。
- **对抗式审查**（3 个审查 agent + 逐条验证）发现并修复：`text_field` 实际只有 ~24px 高（加 `min_size(0,28)` + `vertical_align(Center)` 钉到 28px 与按钮同高）；`button_width` 多算 2px 描边；断点条件编辑行在德/法/俄窄栏溢出（改 `horizontal_wrapped`）；侧栏内容滚动区浮动滚动条压住右侧控件抢点击（改 `ScrollStyle::solid()` 独立占位）；右栏最小宽 240 → 280；技能/插件卡片与 Changes 过滤行在 240px 侧栏 / 长译文下溢出（卡片改两行布局 + 截断、过滤行改换行并去掉与头部重复的刷新）；设置服务商加载提示溢出；Fork/Rewind 序号框未统一；`Icon::Cap` 死代码与 `Icon::Skills` 重复（删 `Cap` 复用其坐标）；新聊天 `+` 测试点击坐标未计 RTL 间距且断言恒真。
- **验证**：`cargo xtask release-check` → workspace 440、eval 21/21、native 22、xtask 8；截图核对主界面 / 文件 / 折叠 / 豆沙绿 / 断点区特写；安装包重建 + 静默覆盖安装。

### 27.6 第二十八轮：服务商多模型 + 聊天模型下拉 + 输入历史 + 系统文件夹选择（2026-12-27）

- **发送失败根因（非代码 bug）**：用户 Tea 档案「1」使用了 Command Code 中转的 93 位密钥（与 `.claude/settings.json` 的 `ANTHROPIC_AUTH_TOKEN` 同值），但 `base_url` 为 DeepSeek 官方 `https://api.deepseek.com` → `authentication_error`。修正档案为 `kind=anthropic`、`auth=bearer`、`base_url=https://api.commandcode.ai/provider`、写入取回的 119 个模型；CLI 实测 `te run` 输出 `pong`、`te models` 返回 119 个模型。
- **服务商多模型**：`tea-host` `ProviderProfile.models`（serde default、`public_view`、`upsert` 规范化 + 缺键保留 / `[]` 清空、单测）；原生端 `ProfileView.models` / `ProfileDraft.picked`、保存、获取模型列表后默认全选；编辑页可用模型多选 chip（✓ / ★ / 全选 / 清空）。**聊天模型弹层** `provider_model_choices`：档案 `models` / 内置 DeepSeek 与 Mock 已知模型 / 追加自定义模型；下拉点选；无列表回退手输。
- **输入历史**：`send_prompt` 成功即 `remember_prompt`（连续去重、≤200）；Composer 固定 id + `TextEditState`；`↑/↓` 回填 / 前进 / 恢复草稿，光标置末，继续输入退出浏览。
- **系统文件夹选择**：新 `folder_picker.rs`（Windows `IFileOpenDialog`，raw-dylib FFI 无新依赖，5 个不弹窗单测）；`app.pick_workspace_folder()` 后台线程 + `UiMsg::FolderPicked`；工作区弹层「选择文件夹…」。
- **验证**：`cargo xtask release-check` → workspace 446、eval 21/21、native 27、xtask 8、`RELEASE CHECK PASSED`；无头测试覆盖 Enter 发送 / ↑↓ 历史 / 档案模型持久化 / 模型下拉。

### 27.7 第二十九~三十一轮：外部审查修复 + 界面精简与重构（2026-12-27/28）

- **第 29/30 轮（外部审查 29 条）**：独立审计后按 P0 / P1 / P2 三波修复，清单 37/37 勾选（详见 `TEA-PLAN.md` §14 与 `tea/RELEASE.md` §15–§16）；随后又在同一工作区并行完成第二轮独立审计 R1–R12 修复（`tea/docs/AUDIT-REMEDIATION-PLAN.md`）。
- **第 31 轮（界面精简与重构）**（用户 8 张截图 + 6 项确认 + 「箭头是不是应该逆时针好一点？其他的暂时没问题」）：核心是**删掉右侧栏、把功能归位到标题栏四菜单与左侧活动栏、设置收拢为 3 页 + 小弹窗**。
  - 活动栏：`LeftView { Skills, Plugins, Files, SourceControl, Items, Memory }`，底部固定设置齿轮；「更改」→「源代码管理」（`Icon::GitBranch`），新增「记忆」（`.tea/MEMORY.md` 查看/保存）；删除侧栏 footer 的 `⚙ 设置` 与 `● 本地`。
  - 标题栏：Tea 瓦片右侧 文件 / 编辑 / 运行 / 帮助 四菜单（`ui/menu.rs`：悬停切换、Esc/外部点击关闭、不可用置灰、窄窗 `…` 溢出）；`编辑` 菜单恢复上次文本焦点后再注入按键，不抢编辑器焦点；`运行` 含 编译/运行/测试（`project_command` 探测 Cargo / npm / CMake / Python，`open_terminal_with_command` 新开外部 PowerShell/cmd 窗口）、F5 系列调试、独立调试窗口、外部终端、Problems、Events & Output。
  - 右侧栏 `ui/right.rs` 整体删除；Items & Tasks 迁入左侧栏视图；Problems / Events / Output 改为 `运行` 菜单小弹窗；`layout_version 3` 迁移旧布局配置；`Ctrl+J` 与内置终端（`rpc::Terminal`、dock、编辑器终端标签、`Ctrl+反引号` 内嵌开关）删除。
  - 独立调试窗口：`ctx.show_viewport_immediate` 第二 viewport「Tea — 调试」（340×660，原生标题栏可拖动，不置顶不抢焦点），复用 `ui/debug.rs`。
  - 设置：只保留 外观与语言 / 模型与 API / 提示词；新会话设置、工作区信任与配置（含安全区）、Host、余额与当前会话改为小弹窗；删除导航底部状态摘要；主题选择改为「无边框纯色 14px 圆点 + 名称」，选中主色文字 + 对勾。
  - `Icon::Refresh` 改为逆时针 300° 弧 + 实心三角箭头（用户确认方向）。
  - 验证：`cargo xtask release-check`（workspace 566 / eval 22/22 / native 38 / CLI 冒烟 / xtask 8）、`cargo fmt --all -- --check`、`clippy -D warnings` 通过；Debug 构建与安装版截图核对（主界面、四菜单、设置 3 页、5 个小弹窗、源代码管理、Items、记忆、独立调试窗口、逆时针刷新图标特写）；诊断钩子 `TEA_UI_STATE` 仅用于自动截图（环境变量未设置时无影响）。
  - 未实跑 / 限制：外部终端与编译/运行/测试未在自动化里真正弹窗执行（只做 `project_command` 单测与代码审查）；独立调试窗口的拖动 / 关闭按钮未人工拖动验证；Linux/macOS 未真机。

### 27.8 第三十一轮后续：新 usage 口径真实模型 A/B（2026-12-28，commit 7449a38）

- 旧 A/B（2026-12-28 之前）由旧 usage 代码生成（DeepSeek `prompt_tokens` 已含缓存命中却被重复计入未缓存输入，导致 prompt 总量 / 缓存率 / 费用失真），只作历史记录。第 31 轮经 Command Code 中转用新口径重跑并归档两份报告：
  - `deepseek/deepseek-v4.1-flash`（Anthropic 端点，`--full-guard --repeat 3`，42 次/臂）：baseline 40/42（95%）vs tea 40/42（95%），task-macro 差 +0.0%（CI [−11.9%, +9.5%]）；tea 步数 7.38 vs 4.88、未缓存输入 146,979 vs 41,395（3.55×）、输出 84,760 vs 43,158（+96%）、缓存命中 93.0% vs 96.4%、平均耗时 36.5 s vs 15.9 s（2.29×）；费用 n/a（定价表缺中转模型 id）。
  - 前沿档 `google/gemini-4-neon`（OpenAI 兼容端点，`--full-guard --repeat 1`，14 次/臂）：baseline 11/14（79%）vs tea 11/14（79%），task-macro 差 +0.0%（CI [−21.4%, +21.4%]）；仅 1 次重复、n=14，仅作初步信号；`claude-fable-5-2` / `gpt-6.3-astra` 因中转 `insufficient credits` 不可用。
- 结论：两模型上 harness 均未提升成功率；完整守卫增加 token / 步数 / 耗时；不宣称「媲美前沿模型」。报告见 `tea/docs/reports/AB-REPORT-r31-*.md`；RustSec 的 `RUSTSEC-2026-0724` 上游迁移追踪（AccessKit #881/#927）与其余 unmaintained 警告说明见 `tea/docs/AUDIT-REMEDIATION-PLAN.md` 与 CI 注释。

## 28. 多 Agent 接管审计：Orca / Magpie / Claude Code 2.1.358 / Codex 0.180.0（2026-12-29）

### 28.1 Orca（`D:/My agent/orca`）
- **结构化会话**：Codex 由 `codex app-server` 驱动（`initialize` → `thread/start|resume|fork` → `turn/start|steer|interrupt`）；Claude 由 Agent SDK / stream-json 驱动。`conversation-adoption` 是**历史收养**（resume 旧 rollout/transcript），不是实时接管；对仍被其他进程写入的会话拒绝收养（Codex 无跨进程线程锁，并发写会静默分叉）。
- **实时 rejoin**：仅在 Orca 自己持有/通过 relay 共享的 app-server 进程中成立（lease 路由、shared server pool、journal 回放、后台任务 handoff 等大量工程）。Tea 无法安全复用外部进程的 app-server，因此对**外部 Codex 运行中线程默认 fork 副本**；对 Tea 自己的线程用 `thread/resume`（可传 `path`）。
- **ACP**：23 个 Agent 的启动规格（grok、opencode、opencode2、omp、antigravity、copilot、kimi、cursor、hermes、kiro、goose、auggie、kilo、mimo、gemini、droid、qwen-code、cline、devin、codebuddy、muse、dsh、qoder-cn）；运输为 **NDJSON JSON-RPC**（非 Content-Length），`session/prompt` 持续到 `stopReason`，期间处理 `session/update` 与服务端 `session/request_permission`。Tea 采用其静态 argv/图标目录与协议形状，自写 std-only 客户端。
- **Agent hooks / Agent View**：Orca 通过写 Claude settings/keybindings 的插件和 hooks 监听外部交互会话、并支持在 Claude TUI 内跳转；Tea 不修改用户 Claude 配置，改为只读 `claude agents --json --all` + 转录扫描 + `--bg` 接管。

### 28.2 Magpie（`D:/tea-scratch/magpie`，MIT）
- “Agent takeover” 指的是 **provider 接管/账号池路由**（把某 Agent 的配置文件原子改成指向 magpie 本地网关），不是会话/进程接管；没有可复用的会话接管协议。
- 可复用资产：247 个品牌图标（`internal/gui/assets/icons/`，SVG/PNG，MIT）、agent 二进制/配置目录/图标映射（`internal/agent/agents.go` 等）、provider 预设/模型目录（`internal/provider/presets.go`、`internal/catalog/bundled/`）。Tea 已抽取 49 个 Agent 图标 + 55 个 Provider 图标（详见 `crates/tea-agents/assets/*-ICON-SOURCES.md`）；不引入其网关/账号池。

### 28.3 CLI 协议实测（本机 2026-12-29）
- **Claude Code 2.1.341 / 2.1.358**：`claude agents --json --all` 返回运行中 JSON（`pid,id,cwd,kind,sessionId,name,status,state,startedAt`）；`--bg --resume <session-id> -- <prompt>` 在后台会话仍存活时复制（`started a copy as <short>`），`stop` 后再次 `--bg --resume` **不带 flags** 则唤醒同一会话（`woke session <short>`）；带 `--model/--permission-mode` 会强制复制。`--bg` 可能触发 npm 包自更新，Tea 子进程加 `DISABLE_AUTOUPDATER=1`。
- **Codex 0.180.0**：`codex app-server` 提供 `thread/list`、`thread/resume`（running 线程 rejoin 语义仅同一 server/daemon 内保证）、`thread/fork`、`turn/steer`（`expectedTurnId` 前置条件）、`turn/interrupt`、`item/*/requestApproval` 服务端请求；`<CODEX_HOME>/thread-writer-locks/<threadId>.lock` 可提示外部写入者。真实 `~/.codex` 中过期 ChatGPT `auth.json` 导致 `cloud config bundle` 超时（20s）并使 `thread/start` 失败；隔离 `CODEX_HOME`（只复制 `config.toml`，无 `auth.json`）秒级成功，且 `thread/resume`/`thread/fork` 传 `path` 可恢复真实 home 的 rollout。Tea 的 `codex-home` 回退即基于此。

## 29. Orca 的同文件修改隔离与 CI 合并工作流审计（2026-12-29，第四十三轮参考）

### 29.1 Worktree 隔离（`D:/My agent/orca/src/main/git/worktrees/**`、`agent-launch/startup-agent-worktree-create.ts`）
- 每个 agent/task 启动前创建独立 worktree 并让 agent 在该目录运行（Orca 支持普通 worktree、稀疏 worktree、CoW 克隆、WSL 路由、SSH/云主机）；创建时 `worktree-base-refresh.ts` 串行快进本地 base 分支以避免 ref-lock 竞争，`worktree-base-divergence.ts` 以 `merge-base` + 限长 `rev-list` 判断可否复用 prepared checkout（超过 100 commit 或无共同祖先回退冷创建）。
- 删除时 `removal/worktree-removal-preflight.ts` 检查 dirty/未跟踪/子模块，非 force 拒绝；`worktree-branch-removal.ts` + `verified-merged-branch-guard.ts` + `local-branch-merge-proof.ts` 用 `git merge-tree`/已合并证明 + compare-and-delete 保护未合并 commit；`main/master/远程默认分支` fail-closed 保护；失败创建回滚才允许强制删分支。Windows 还有专门的进程树、句柄占用、路径比较处理。
- Tea 采纳（简化本地版）：每 spawn 一个 agent 建 `.tea/worktrees/agents/<id>` + `tea/agent-<id>`；清理用安全 `git branch -d` 保留未合并分支；`.tea/` 写入 `.git/info/exclude`；未实现稀疏/CoW/WSL/SSH/子模块特判（依赖 git 自身拒绝）。

### 29.2 合并与 CI（`src/main/github/client/merge/pr-auto-merge.ts`、`src/main/github/client/check/*`）
- Orca 不在本地做三方合并：agent 分支推到远端开 PR，合并交给代码托管方：`gh pr merge --auto --merge|--squash|--rebase`；若仓库要求 merge queue（`detectRepositoryMergeMetadata`）则用 GraphQL `enqueuePullRequest`（带 `expectedHeadOid`，若禁用 auto-merge 也走 enqueue）；PR 检查（`get-pr-checks`、`pr-check-rollup`、superseded runs 等）决定何时可合并。冲突摘要由 `src/main/github/pull-requests/conflicts/conflict-summary.ts` 提供。
- 结论：Orca 的「同一个 CI 合并」= worktree 隔离 + 托管方 CI 门禁 + auto-merge/merge queue；本地不直接写主检出。Tea 是本地 IDE，故实现**本地等价物**：先把 agent worktree 改动提交到 `tea/agent-<id>` 分支 → 临时 detached integration worktree 中 `git merge --no-ff` 做**三方合并** → 运行项目检查（`tea-runner` 自动探测 build/test，可 `--check` 覆盖）→ 全部通过且主工作区仍干净才落地（**默认**在主工作区做真实 merge commit，使分支成为祖先以便安全删除；`--no-commit` 才把合并结果以未暂存改动 apply）；同文件不同区域的两个功能改动自动合并，只有真实冲突才失败并保持主工作区不动；失败/冲突清理临时 worktree。不实现远端推送/PR/GitHub Merge Queue。
- 对齐 GitHub「Update branch」：`te agents sync <id>` 把 main 合入 agent 分支/worktree，冲突标记留在冲突文件，解决 `git add` 后由 `te agents merge` 提交并落地；默认 merge 产生真实 merge commit（等价 GitHub merge commit 模式），`--no-commit` 对应本地暂存审阅。Orca 中这一步由 GitHub UI/托管方 mergeability 处理（`conflict-summary.ts` 等），Tea 本地用 git merge 实现。
- 修正：共享工作区同文件重叠不应默认暂停后写者（两边可能都在实现需要的功能）——Tea 默认 warn 仅提示，严格 `pause` 为 `TEA_AGENT_CONFLICT_POLICY=pause` opt-in。

### 29.3 启动信任（`src/main/agent-launch/trust/*`、`src/main/claude/configuration/claude-folder-trust-file*.ts`、`claude-git-trust-root.ts`）
- Orca 在启动 agent 前预写工作区信任，避免首次启动菜单/提示吞掉草稿 URL：Claude 写 `~/.claude.json`（或 `CLAUDE_CONFIG_DIR` 对应文件）`projects[<key>].hasTrustDialogAccepted=true`，`<key>` 为 NFC、Windows 使用 `/` 分隔的路径；持 `${config}.lock` 目录锁；Claude 2.1.63+ 对 linked worktree/子目录按**主 git checkout 根**（或 bare common git dir）查 trust。
- Tea 采纳：worktree 自动隔离启动 Claude 前，用 `claude::grant_claude_workspace_trust` 对主 checkout 根写同一字段（保留其余键、`${config}.lock`、失败 best-effort、`TEA_CLAUDE_AUTO_TRUST=0` 可关闭）；真实 `D:/My agent/tea` worktree 验证通过。

### 29.4 与 Tea 文件锁/冲突协调的关系
- Orca 的隔离靠「不同工作目录」，合并靠「租户 CI 门禁」；在共享工作区同时写入的场景由各方 Agent CLI 自理，没有跨 Agent 文件锁。Tea 额外提供 `tea-tools::lock`（进程内 claim + fs2 文件锁，写工具读前加锁至写后）覆盖 Tea 自身 Runner/子代理/RPC 多进程；Hub 再对共享工作区活跃 Agent 做转录级写路径重叠检测并暂停后写者（`te agents resume` 恢复）。

## 30. Kettu（`KettuAI/Kettu`）审计与 Tea 借鉴（2026-12-30）

> 克隆位置：`D:/My agent/Kettu`（浅克隆，单 squash 提交 `2edaff5`；GitHub 立即数据 2026-12-30）。许可证 AGPL-3.0-only + affectUI §7 例外（`src/renderer/src/components/affect` 为 affectUI 自有许可、非 AGPL）；`packages/plugin-api` MIT。

### 30.1 项目目的与定位
- **一句话**：面向终端编码 Agent 的 Electron 桌面工作台（"Beauty is productivity"）——**它只做 GUI，不实现任何 Agent**（`AGENTS.md`），把用户本机已安装、已有账号/订阅的 CLI Agent 复用进来，提供多 Agent 并排、审批/提问卡片、Git worktree 隔离、Artifacts、工作流/定时任务、插件市场、端到端加密远程访问（Web/移动端/SSH/Daemon/Docker）。
- 规模与热度：2026-10-20 创建，约 10 周后 **3,426 stars / 266 forks**；data 面 161 个 release（v0.1.105~v0.2.1 在 12-24~12-30 期间几乎每天数版）；5,265 个 dev 提交、5,200 个已合并 PR；1,694 次提交来自主作者 `Amigoer`（其后是 bot 294、社区 14）。Open issues 2,187 / closed 6,588（近一周新开 ~1,700、关闭 ~1,260）。
- 支持的 Agent：README 列 **52 款**；7 个原生接口（Claude Code 走 Claude Agent SDK、Codex 走 `codex app-server`、OpenCode server、Pi RPC、Cline SDK、DeepSeek Harness SDK、ZCode CLI），其余 45 款走 **ACP**（`@agentclientprotocol/sdk`，默认 ACP 加变体）；注册表 `src/agent-host/catalog.ts` + `src/agent-host/agents/*.ts`（53 个模块含 1 个测试 fake），驱动分发 `src/agent-host/drivers.ts`。复用用户登录 shell 的环境（`shell-env.ts`）与 CLI 自己的配置目录（`CLAUDE_CONFIG_DIR`/`CODEX_HOME` 等），API Key 写回用户的 CLI 配置。
- 许可与账号：本地/局域网全部功能免账号；Kettu 账号（OAuth）仅用于中继/网页版/推送/发布/问题上报；中介模型费用归用户自己的账号；无第一方遥测（仅下载统计，可切「仅 GitHub」）；Mac 签名+公证（`codesign`/`spctl` 验证），Windows 构建未签名，Linux AppImage 需 `libfuse2`。

### 30.2 架构要点（`src/` 8,410 文件 / 3.24M LOC，其中约 37% 为测试）
- **Electron 多进程**：main（~158k 非测试 LOC，窗口/菜单/设置/更新/权限）→ preload（5 个隔离脚本，`window.kettu` 窄桥）→ renderer（React 19 + Zustand + Tailwind v4，~836k LOC，同一份代码编译出桌面端与 `app.kettu.sh` Web 客户端）。Electron `utilityProcess.fork` 另起 `agent-host`（~680k LOC，agent 会话/git/MCP/artifacts/市场/工作流/bots，SQLite `node:sqlite` 在 worker thread 跑 `threads.db` 与 `search.db`）、`terminal-host`（node-pty + xterm.js）、`plugin-host`（每插件一个 QuickJS-WASM 实例，仅 JSON 跨边界、白名单 host 函数）、`remote-host`（设备加密连接）、`device-host`（iOS/Android 设备控制）；`src/daemon` 是在纯 Node 下复用同一批 host 的 `kettu` CLI（无头服务/Docker）。
- **会话模型**：Thread（SQLite 持久化）→ 最多 9 分屏（`MAX_PANES = 9`），每格独立 session/侧栏/终端/worktree；`worktrees/manager.ts` 创建与清理 git worktree 并复制本地文件、跑项目 setup；`sessions/fork.ts` Fork/Rewind；跨 Agent 交接 `carried-context.ts` 带约 16k token 历史并收紧权限模式；`threads` 有子 Agent 视图。
- **远程**：Noise 握手（配对 `Noise_IK_25519_AESGCM_SHA256`，配对码用 `IKpsk1`）+ WebRTC DataChannel（`node-datachannel`，无 TURN，有中继回退，默认 `relay.kettu.sh`，自建在 `KettuAI/relay` Go 仓库）；局域网/Tailscale/SSH 直连免账号。
- **扩展**：Marketplace（Plugins / Skills / MCP 服务器一键 OAuth / 工作流 / 主题）；MCP 走回环 router，按调用方发 token，保留 key 在 host 并把不受信服务器的变更工具隐藏（`mcp-router/router.ts`）；`native/mcp-bridge` 接 stdio-only 客户端；工作流是带 gate 与 worktree 的流程图引擎（`workflow/engine.ts`），Routines 为单调度器，Bots 接聊天频道。
- **原生 sidecar**：Go（`native/bridge` 回环协议/凭据代理，~4.1k LOC）、Rust（`native/browser-host` Chrome Native Messaging 桥、`mcp-bridge`、`ios-device` ~7k LOC）、Swift（`dock-tile-plugin`、`ios-usb-capture`）、C（`process-control` N-API 附加组件）；Computer use 调 `cua-driver`（MIT，构建期按 SHA-256 固定下载并随包分发），Remote Desktop 调 `kettu-remote-desktop`（同为固定 SHA-256 下载），`scrcpy-server` 5.1 同。
- **安全面**：Electron 基线扎实（所有 ~18 个 BrowserWindow 均 `sandbox:true/contextIsolation:true/nodeIntegration:false`、严格 CSP、权限白名单、IPC 校验 sender）；secret 用 Electron `safeStorage`；更新清单 Ed25519 验签（`update-keys.json` 双 key 轮换）。**但 Agent CLI 以完整用户权限运行、无 OS 沙箱**；prompt-injection 只有局部处理；`SECURITY.md` 极简（仅最新版、只接受私下上报）。

### 30.3 优点
1. **定位精准、覆盖极宽**：把 52 个 Agent 统一到一个 GUI，7 个原生集成 + 45 个 ACP，复用用户已有 CLI 与账号，不转售模型、不扣模型账单——对「多 Agent 并排对比/协作」是当前开箱即用度很高的工作台。
2. **产品完成度高**：并排九宫格、worktree 隔离、跨 Agent 交接/分叉/插话、审批 Diff + 风险命令标记、结构化提问卡片、Artifacts（网页/文档/幻灯片/画布，版本、批注、导 Word/PPT、发布 kettu.page）、内置浏览器与 Computer use、设备控制、Routines/工作流/用量环形图、Marketplace、命令面板、中英双语——功能密度在同类开源项目里罕见。
3. **随处可接力**：原生 iOS/Android/HarmonyOS + Web + SSH + 无头 Daemon + Docker，Noise E2E 加密、可自建中继，本地优先且无对话遥测。
4. **工程纪律成熟（对一个 10 周项目而言）**：1,929 个测试文件 / ~22,900 个用例（37% LOC 是测试）、自定义 lint 3.6k LOC（颜色 token、对比度、test-hygiene、文件大小棘轮、颜色字面量禁用）、Vitest 4 个 project、网络守卫、Xvfb 下的 GUI 冒烟（中英双语逐页点击+截图）、3 OS 打包冒烟、`harness-checks` 每 6 小时针对新 Agent 版本回归并自动开 issue、CodeRabbit AI 初审、生产依赖 6 个中 5 个精确锁版本、构建期二进制固定 SHA-256、更新清单签名。
5. **文档/贡献规范清晰**：README 中英各 100KB、AGENTS.md 24KB（性能/UI token/复用许可规则），CONTRIBUTING 23KB，Conventional Commits + CLA。

### 30.4 缺点与风险
1. **体量与总线因子**：10 周堆出 3.24M LOC / 8,410 文件 / 1.14 GB git 仓库；186 个文件 >2,000 行（`sessions.ts` 46,681 行、`sessions.test.ts` 54,208 行），lint 棘轮把 105 个超限文件「冻结」在现状；5,200 个已合并 PR 中绝大多数由主作者一人完成，CONTRIBUTING 自述两轮评审「目前都是自动评审」，人工评审带宽是最突出的长期风险。
2. **质量债与碎片**：9 个 pnpm patch（含 app-builder-lib、@electron/notarize、agent-device、pdfjs-dist）需随每个版本维护；`xlsx` 从非 npm 的 CDN tarball 安装；1,498 个 lockfile 包；有 deprecated transitives（tldts-core、uuid 等）；ROADMAP 与 README 存在不一致（48/52 个 Agent；Android 已发布却写在「以后」）；AGENTS.md 的 Agent 描述滞后；主进程注释有中文违反自身英文规则。
3. **Electron 体量与运行时开销**：安装包 192–285 MB（AppImage 232–285 / dmg 229 / NSIS 192 MB）、安装后多进程常驻（main + agent-host + terminal-host + remote-host + device-host），对低配机/内存敏感用户不友好；这是选 Electron 的固有权衡。
4. **安全面天然巨大**：产品本身就是让 Agent 执行任意 shell，再加 Computer use、Remote Desktop、SSH、WebRTC 中继、QuickJS 插件、浏览器与 daemon；Agent CLI 无 OS 沙箱；`SECURITY.md` 很薄、只支持最新版；AGPL + affectUI（非 AGPL 的 Pro 组件）让再分发/商用集成有许可摩擦。
5. **Issue 洪泛与稳定性**：一周 ~1,700 新 issue（大量具体 bug 报告），open 2,187，triage 明显跟不上；版本密度极高（一周 8+ 个 release，v0.1.105→v0.2.1），功能快速迭代期回归风险不小；`harness-checks` 也说明外部 Agent 版本变化是持续的兼容负担。
6. **可访问性与国际化**：仅中英两种语言；部分 Agent 不报告 plan 用量，fork/ACP 能力依赖 Agent 版本（ROADMAP 里的计划外缺口明确列出）。

### 30.5 对 Tea 的借鉴（不照搬）
- **可借鉴的产品模式**：① 审批「Diff + 风险命令标记 + 一键放行/拒绝」与**多步提问卡片**（比逐条弹窗省事）；② **跨 Agent 交接**（带 token 预算的历史摘要 + 收紧权限）；③ **Artifacts 的版本/批注/导出/发布**思路；④ Marketplace 的「一键 OAuth MCP」与按风险分级的插件权限；⑤ Routines（定时任务）+ 用量环形图；⑥ 命令面板与九分屏布局（Tea 已有部分）。
- **Tea 已有的差异优势**：Rust 原生（无 Electron/Node）体积与内存低一个量级；有真正的 harness 内核（工具/策略/审批/验证门禁/证据）而非只做 GUI；已有 `tea-agents`/ACP + 51 Agent/59 Provider 目录、worktree 隔离、文件锁与合并协调、tea-team/orchestrator、tea-market、tea-cua。
- **应避免**：单体大文件（`sessions.ts` 4.6 万行）与「自动评审代替人工评审」——Tea 应保持模块化与测试审查；不要为追功能密度牺牲核心可靠性；不要引入 AGPL 不兼容代码（Kettu 是 AGPL-3.0，**不能抄代码**，只能借鉴交互与架构思路）。

## 31. 第五十轮：Kettu 借鉴落地与跨 Agent 互通协议 `tea-bus`（2026-12-30）

- **改动审阅**：`ToolResult.pre_images`（path / handle / existed）+ `file/changed`（handle/existed）→ Source Control 默认作用域「AI 改动」+ 全宽双边对比（`ui/changes.rs`、`diff::side_by_side` LCS 对齐）+ 确认（`change_accept`）/ 撤销（`change_revert`，恢复 pre-image 或删除新文件，并保存当前内容为新 pre-image 可再撤销）/ `artifact_read`。对应 Kettu 的「Diff 审批」，但做成**逐文件确认/撤销**并把快照落在会话事件日志里（不依赖 git）。
- **Agent 互通总线（`crates/tea-bus`）**：每 workspace append-only JSONL + fs2 锁（同 tea-team 模式）：`PeerState`（状态 / 当前任务 / 进度 / 当前操作 / 任务 / 用量）+ 全局递增 transcript（user/assistant/reasoning/tool_call/tool_result/notice）+ 消息（inbox/read）+ handoff。**一个协议三端共用**：Tea 内核（每回合/每步发布 + 7 个 `agent_*` 工具注册进 ToolRegistry）、`tea-mcp-bridge team`（Claude/Codex/ACP 通过 MCP 使用同一组工具）、Hub（把发现的 Claude/Codex/ACP/Tea 会话状态与时间线增量同步进总线）。与 Team 板（任务协作）互补：Team 板管任务/评论，总线管完整状态/聊天/操作。CLI `te bus …`。
- **Kettu 借鉴归位**：审批卡风险徽标 + Diff 预览（write/edit/patch）；`Ctrl+Shift+P` 命令面板；上下文弹层用量环图；提问卡片（已有选项/多选/文字/超时）核对保留。未做（留下轮）：Artifacts 版本/批注/导出、Marketplace 风险分级 + 一键 OAuth MCP、Routines、Agents「交接给…」按钮、bus inbox 自动注入内核提示。
- **约束**：Kettu 是 AGPL-3.0，未复制任何代码，只借鉴交互与架构思路；全部实现为纯 Rust。

## 32. 第五十一轮：隐式状态机审计与显式化（S1，2026-12-30）

- 4 路只读审计产出 `D:/My agent/TEA-STATE-MACHINES.md`（~45 个隐式状态机：native UI / kernel+rpc / orchestrator+agents+team+bus / AX 可观测面；每项含位置、表示、问题、决策）。
- 决策：每个生命周期一个显式枚举 + `key()` 线格式 + 纯转移 + 穷举测试；状态经 `get_state` / `tea-bus` / `ui_snapshot()` 同时服务 UX、DX、AX。
- S1 落地：`tea-rpc` `SessionPhase` + `get_state.phase` + `pending_approvals/questions/consents` + approval Drop 守卫 + EOF 清理；`tea-bus` `is_live` / `expire_stale(_except)` / `live|stale` + Hub 单写者与 Unknown→Offline；`tea-native` `session_phase()` / `ui_snapshot()` + 5 项卡死/丢消息修复（send_prompt 无 RPC 不吞消息、awaiting_turn_start 30 s 超时与 Esc、approval_busy 复位、armed prompt 清理、聊天停靠侧栏时折叠自动回主区）。
- 未做 → 下一轮（S2+）：kernel turn/taint/verification 枚举化、pending 统一注册表、canonical `AgentState`、Team 任务转移规则、orchestrator Task FSM、native overlay 栈与 MainSurface 解析、自动验证走 guard/hook、computer consent app 级作用域。

## 33. 第五十三/五十四轮：状态机 S2+ 收口（T1–T8）与「调用追踪 / Agent Trace」（T9）（2026-12-30）

### 33.1 S2+ 逐项收口（对应 `TEA-STATE-MACHINES.md` 的 S2+ 待办）

- **T1 auto-verify 走 guard/hook**（安全修复）：此前 kernel 自动 `verify` 直接 `execute_with_step_timeout`，绕过 `guard_call` 与 `pre_tool` hooks，WorkspaceWrite 下仓库 build/test 命令无需审批即可执行；现在先 `guard_call(&call, taint.is_tainted())` 再 `run_pre_tool_hooks(&call)`，拒绝/阻断不执行并走既有 `[auto-verify]` 失败反馈（仍计入每回合 ≤2 次）。
- **T2 Computer Use consent app 级作用域**：`ensure_app_consent` 不再因会话 `system_input` 授权提前通过；逐应用授权（`app_id` + stamp）必须独立满足。
- **T3 orchestrator Task FSM**：`TaskStatus::can_transition` 单一转移表；`claim_and_spawn_locked` 原子抢占（同任务不会双 worker）；`steer()` 仅 Running/WaitingApproval 且活跃句柄时接受，Queued/Paused/终态明确报错（不再静默丢文本）；`pause` 仅 Queued/Running/WaitingApproval；新增 `resume()`（Paused→Queued，等旧句柄释放再 claim，保留中断输入与排队 steering 到 `pending_inputs`）；新增 `follow_up()`（paused 追加输入并恢复；done/failed 显式重开 `→ Queued` 在同会话跑新回合；cancelled/queued 报错），RPC `task_steer` 与 `te task steer` 走 `follow_up` 保持用户「给任务追加指示」语义。
- **T4 Team 转移规则**：认领不抢占 owner；仅 current owner 或 user 可释放；完成需 owner 且依赖全 done（user 可完成他人任务）；终态锁（非 user 对 done/cancelled 拒绝所有 task_update，评论仍可；user 可 terminal→todo/in_progress 重开，done↔cancelled 禁止）；依赖必须存在。
- **T5 RPC pending 注册表**：三张 map 合并为 `PendingRegistry`（`PendingInteraction{id, kind, info, state, tx}` + session counters；`PendingKind::{Approval, Question, Consent}`、`PendingState::{Pending, Resolved, Expired, Abandoned}`、`PendingStateCounts`）；`get_state` 保留 `pending_approvals/questions/consents`（每条含 `state`）并新增 `pending_state_counts`；重复/过期响应拒绝；`PendingGuard`/cancel/EOF/Shutdown 走 `abandon_all`。
- **T6 kernel turn/taint/verification 枚举化**：`TurnTerminal{Finished, MaxSteps, Cancelled, Error, Blocked, Interrupted}`；RAII `TurnGuard` 保证每个 `turn/started` 恰一个匹配 `turn/ended`（Drop 时以 `interrupted` 关闭）；回合开始先 `recover_orphaned_turn`（磁盘上未闭合的 turn 合成 `turn/ended{outcome:"interrupted",recovered:true}`）。`TaintState{Clean, Tainted{reason, source: TaintSource, tool, call_id, since_seq}}` + 纯函数 `reduce_taint(&[Event])`（折叠 `taint/raised`/`taint/cleared`），kernel 全部 taint 状态由它派生。`VerificationStatus{NotRun, Passed, Failed, Denied, Skipped}` 替代 `verified_ok`/`last_verify_failed`/`verify_not_applicable` 三布尔，`verify/result.status` 输出 `passed/failed/denied/skipped/not_run`（serde alias 兼容旧 `ok/error/not_applicable`）。遗留：`tea-rpc` 的 `taint_state` 可后续委托 `reduce_taint`。
- **T7 canonical `AgentState`**：`crates/tea-bus/src/state.rs` 定义 `AgentState{Starting, Working, WaitingApproval, WaitingInput, Paused, Blocked, Idle, Done, Failed, Stopped, Offline, Unknown}` + `PauseReason`；`AgentStatus ↔ AgentState ↔ PeerStatus ↔ MemberStatus` 穷举映射表（无通配）：`Unknown → PeerStatus::Offline`（online=false，绝不冒充 idle/online），WaitingInput 保留，Paused 经 `AgentSummary.paused`/`pause_reason` 发布到 bus 与 team（`sync_team_board` 始终投影 `MemberStatus::from(canonical_state)`）。
- **T8 native overlay / Esc / MainSurface**：`MainSurface{Chat, File{path}, Diff{path}, AgentDetail{key}, NewAgentForm, Team}` 由 `resolve_surface()` 单函数解析并贯穿 `draw_main`；`select_view` 清空 `agents.selected`；`blocking_modal_active()` 门控 palette 与标题栏搜索；`dispatch_escape` 按顶层优先单一分发（审批/提问/consent 吞掉 Esc fail-closed → 删除会话确认只关确认 → 未保存确认 → 命令面板 → chat_drag/rail_drag → 临时菜单 → 非阻塞浮窗 → 设置窗口（前台/窗口存活才关）→ 主窗口）；`window_order()` 显式层级 + `draw_blocking_modals` 最后绘制；Esc 清除 `rail_drag` 后松手不提交落位。

### 33.2 T9「调用追踪 / Agent Trace」

- 参考工具审计：`matt1398/claude-devtools`、`xingguo-yang/agent-trace`（Codex Rollout Trace viewer）、`ThinkWatchProject/ThinkWatch-Lite`（本地网关记录每条请求）、`alexfazio/cc-trace`。结论：本地 transcript 不能 100% 还原真实 wire 请求（Claude Code 的 `api-request-blob` 仅覆盖部分 tail hash；Codex rollout 不记 wire tools 与请求体），因此两条腿并行：**Tea 自身在模型调用点直接记录真实请求** + **外部 Agent 经本地回环捕获代理 tee 真实 HTTP 请求/响应**，辅以只读 transcript 解析器查看历史日志。
- `tea-trace`：模型 `TraceRecord{seq, ts_ms, session_id, source, role: CallRole(Main|Planner|Verifier|Summarizer|Subagent|SideQuery|Compaction|Other), role_label, user_input, request: ModelRequest{model, system, messages, tools, params}, response: ModelResponse{text, reasoning, reasoning_signature, tool_calls, finish_reason, usage}, tool_results, note}`；按会话 `<session dir>/trace.jsonl` 追加（无上限/无截断，torn line 容忍，每目录进程内互斥保证 `seq`）；Claude Code 解析器按 `api-request` 的 `base/keep/tail` + `api-request-blob` + sha256(compact sorted JSON) 校验重建完整 wire messages（缺失槽位保留占位并写 note）；Codex 解析器按 response group 关闭调用；`tea_events` 尽力解析旧 `events.jsonl`；`discover` 与 `search`（字段 + snippet）。
- `tea-capture`：手写 tokio HTTP/1.1 捕获代理（Content-Length / chunked 请求体、`Expect: 100-continue`、`Connection: close`；上游 `accept-encoding: identity`；响应 chunked 逐块 flush 同时累积完整 body；SSE 解析 Anthropic messages / OpenAI Responses / chat completions 生成 `ResponseSummary`；敏感头 `authorization/x-api-key/api-key/cookie/proxy-authorization/set-cookie` 打码 `***`；`CapturedExchange` + `JsonlSink`；`ProxyHandle::stop` 幂等并释放端口）。
- 记录接入：`tea_core::trace`（`TraceTarget`/`TraceResponse`/`request_view`/`record_call`，每目录全局互斥 append；`TEA_TRACE=0|off|false` 关闭；错误吞掉不影响回合）；主循环每步一条（真实 `req` + reasoning/signature/tool_calls/finish_reason/usage）、压缩摘要（Compaction）、planner（Planner）、`ProviderVerifier::with_trace`（Verifier）、子代理（Subagent，写父会话 trace）、RPC 旁问（SideQuery）；`ProviderVerifier::with_trace` 已接入 tea-rpc / tea-orchestrator / tea-cli（run/tui）。
- 外部 Agent 捕获：`tea-native::trace_service`（`TraceCapture` 启动/停止代理，设置 `TEA_CAPTURE_CLAUDE_BASE_URL` / `TEA_CAPTURE_CODEX_BASE_URL`；上游 `ANTHROPIC_BASE_URL` 环境变量 > `~/.claude/settings.json` `env.ANTHROPIC_BASE_URL` > 官方；Codex `~/.codex/config.toml` `model_provider` + base_url > 官方；捕获交换写 `<config dir>/agent-trace/captured-<route>.jsonl` 并可转 `TraceRecord`）；`tea-agents` 在 spawn 时读这两个环境变量（Claude Code 注入 `ANTHROPIC_BASE_URL`，Codex 以 global `-c model_providers.<provider>.base_url="…"` 覆盖，ACP 不经过代理）。
- UI：设置 → Agent Trace / 调用追踪（开关默认开 + 状态 + Open 按钮）与独立窗口 `tea-trace-window`（来源徽标会话列表、角色筛选、关键字搜索 + 片段、完整只读详情 + Copy），i18n 6 语言 +34 键；`TEA_UI_STATE=trace=1` / `settings=agent_trace`。
- 生命周期：`trace.jsonl` 位于会话目录内，`tea_workspace::sessions::delete_session` 的 `remove_dir_all` 随之删除（测试覆盖）。

## 34. 审计修复轮（2026-12-31）：四组外部审计结论核查与工程欠账偿还

- 审计方法：4 路只读对抗审计（性能工程 / 门禁闭环 / 安全默认值 / 治理与文档漂移），逐条对 HEAD `814b2aa` 取证并要求先尝试反驳；完整逐条判定与修复决策记录在仓库 `docs/audits/2026-12-30-four-claims.md`、计划在 `TEA-PLAN.md` §47。
- 成立并修复：perf_bench 全 ignore 无断言（→ `xtask perf-check` 预算门禁 `docs/perf/budgets.json` 15 标签 5×/6× 余量 + 每周 `perf.yml` + 新增 500 KiB/键入基准 + 非忽略大文件测试）；README 性能/产物数字过期（→ 实测当前构建并保留 2026-12-27 历史标注）；无启动分段/帧计数（→ `perf.rs` + `TEA_PERF=1` + `ui_snapshot()`）；插件 72 测试不在 CI、actions 未 pin、无许可门禁（→ CI SHA pin + 工具链 1.101.0 + 插件任务 + docs/license/cli-smoke 门禁；离线 `license-check` 替代 cargo-deny）；`release-check` 缺 `--all-targets/--locked`/硬编码 0 failed/不隔离配置目录（→ 重写为按 `test result:` 真实计数 + 全旗标 + 隔离 + fmt/clippy/插件步骤）；API key 明文（→ Windows DPAPI `dpapi:v1:` + Unix 0600 + `te provider` CLI + 加载即迁移 + opt-out + OAuth token 封装）；CLI 默认 full-access（→ workspace-write）；审计插件从默认分支拉源码（→ 固定 `tea-audit-v1.0.0` + 编译期 SHA-256 清单校验 + `INSTALL.json`）；治理文档缺失、README 24/31 与 22/24 与 7/9、rustfmt/clippy 注释矛盾、计划文档未入库、巨型文件（→ 四份治理文档、README/HELP 全面修正、`docs/plans/` 快照、`kernel_tests.rs`/`app_tests.rs`/`ui_tests/` 目录化拆分）。
- 判为不成立或 BY_DESIGN 不改：tea-eval 其实已在 CI 运行；`release_check` 本就先看退出码；`trace.jsonl` 默认开/无上限/全保真（用户明确要求）；安装包不签名与 `release/` 不入库（用户要求）；“安装包大小变两次”中的 11,665,441 B 是 makensis 写文件中间态；无仓库 `rust-toolchain.toml` 是第 25 项可移植性决议（改为 CI 钉 1.101.0）。
- 编辑过程教训：UI 测试文件拆分改变 libtest 执行顺序，暴露并修复了 pre-existing 的进程级 `TEA_CONFIG_DIR` 竞态；xtask `prop_bug_112` 通过改 cwd 测试导致并行测试读到假 checkout，改为纯函数 `repo_root_for(Some(cwd))` 不再改全局 cwd。
