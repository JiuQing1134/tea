<!--
Tea 使用帮助 — 单一来源：桌面端「帮助 → 帮助文档」窗口直接嵌入本文件
（crates/tea-native/src/ui/help.rs，通过 include_str! 读取）。
下方两段各由一行语言标记注释分隔（先 zh，后 en；标记写法见 help.rs 的 ZH_MARKER / EN_MARKER）。
修改内容时请同时更新中文与英文两段，并保持快捷键表与 ui::handle_shortcuts、ui::menu
以及 CLI 的 clap 定义一致。

Tea Help — single source of truth: the desktop "Help → Documentation" window embeds this
file (crates/tea-native/src/ui/help.rs, include_str!). The two language sections are
separated by a single-line language marker comment each (zh first, then en; exact text in
help.rs: ZH_MARKER / EN_MARKER). Keep both sections and the shortcut / CLI tables in sync
with the code.
-->

<!-- lang:zh -->
# Tea 使用帮助

Tea 是一套用纯 Rust 实现的编码与办公 Agent Harness，以及同一仓库交付的原生桌面 IDE（`tea-native`，eframe / egui + OpenGL，无 WebView、无 JavaScript）。本页可随时从菜单 `帮助 → 帮助文档` 打开，介绍 Tea 的组成、全部快捷键、桌面设置要点与 `te` 命令行用法。完整参数以 `te --help` 和 `te <命令> --help` 为准。

## 1. Tea 是什么

- **Agent 内核（`te` CLI / sidecar）**：负责上下文工程（分层系统提示词、自动 / 手动压缩、模型自管上下文）、工具调度（读写文件、补丁、shell、搜索、web_fetch、Office 文档、子代理等）、权限审批、停止前验证门禁、安全隔离（沙箱、taint 防护）与只追加的事件日志。
- **桌面端（`tea-native`）**：原生图形界面，通过 JSONL RPC 驱动 `te rpc` sidecar，提供聊天、文件编辑器、全局搜索、Source Control、Items / Tasks 编排、Skills / Plugins / Memory、独立调试窗口与外部终端。
- **模型服务商**：DeepSeek（默认，`deepseek-flash` / `deepseek-v4-pro`）、Anthropic Messages API、任意 OpenAI-compatible 端点；CLI 另有离线 `mock`（仅用于测试与演示，桌面端不提供）。
- **会话持久化**：Tea 的主目录是用户文件夹下的 `~/.tea`（与 `~/.claude`、`~/.codex` 同级，Windows 为 `C:\Users\<用户名>\.tea`），配置文件与聊天记录都放在这里。每个工作区的会话事件写入 `~/.tea/projects/<项目键>/sessions/<会话 id>/events.jsonl`（项目键 = 工作区文件夹名 + 8 位路径哈希，例如 `tea-a1b2c3d4`），产物仍写入工作区 `.tea/artifacts`。会话可随时 resume、fork、rewind、export 或删除；旧版工作区 `.tea/sessions/` 中的会话仍可见，并会在首次访问时自动迁移到 `~/.tea`。
- **适用范围**：Rust / Python / C / C++ 项目，以及 docx / pptx / xlsx 办公文档。

## 2. 界面与工作区

- **工作区**：`文件 → 打开工作区…`（File → Open workspace…）选择项目文件夹，或点击输入框下方的文件夹 chip。项目级配置 `.tea/tea_config.toml`（MCP 为 `.tea/mcp_config.toml`）只有在信任该工作区后才生效（见第 3 节「工作区信任」）。
- **布局**：最左侧活动栏依次为 Skills / Plugins / Files / Source Control / Items / Memory / Chats，底部是设置齿轮；点击活动栏的对话气泡（Chats）图标会在整个侧边栏显示聊天记录管理器（顶部「新建对话」按钮 + 会话列表，可选会话、查看运行状态、右键或「…」进行恢复 / Fork / Rewind / 复制 id / 删除），其他视图不再在底部常驻聊天记录小面板；主列是聊天或文件标签页。调试器是独立窗口，从 `运行 → 打开调试窗口` 打开。
- **标题栏搜索**：居中的全局搜索框。`Ctrl+P` 只搜文件、`Ctrl+Shift+O` 只搜符号、`Ctrl+Shift+F` 只搜文件内容；输入后约 100 ms 防抖刷新结果，`↑ / ↓` 选择、`Enter` 打开、`Esc` 清空并关闭。
- **Chat 模式（对话）**：输入框左下角切到「对话」。消息直接进入当前会话：流式回答、工具卡片、审批弹窗、Markdown 渲染。工具卡片可点击标题行（read 旁的箭头/图标）折叠或展开；read 等工具输出按文件类型渲染（Markdown 渲染为文档、Python/Rust 等代码语法高亮、diff 红绿着色）。回合运行中仍可继续发送（进入队列，回合结束后自动发出，可在队列条上「立即发送 / 清空」）。支持粘贴（`Ctrl+V`）或拖放图片（PNG/JPEG/GIF/WebP，按内容校验；超大图自动缩放/压缩），每条消息最多 9 张、合计不超过 40 MiB；仅 Chat 模式支持图片。
- **Task 模式**：切到「Task」后发送即把任务派发给编排器（Items / Tasks）。可在输入框下方选择归属的 Item（默认 Inbox，也可新建）。每个任务拥有独立会话、审批与验证报告；在 git 仓库中自动使用 worktree 隔离。在 Items 视图里可暂停、取消、引导（Steer）、查看差异（Diff）、应用（Apply）与清理（Cleanup）。Diff 与 Apply 包含新文件、二进制文件和 agent 的提交。有未提交文件或独有提交时清理会被拒绝，按钮变为「放弃更改」。
- **Items / Tasks**：Item 是持久化的工作主题（标题、目标、简报、关联项目），把相关任务与交付物归在一起；Task 在后台并发执行（桌面端默认最多 3 个）。只有本机派发的任务会自动启动；随克隆仓库带来的排队任务保持排队并说明原因。打开的工作区是仓库子文件夹时，任务在 worktree 的同一子文件夹中工作。
- **编辑器**：从 Files 视图打开文件成为标签页（语法高亮、Office 预览、断点 gutter）。`Ctrl+S` 保存；关闭未保存的标签页或窗口会先确认；手动修改的草稿按「工作区 + 路径」原子保存，重新打开时恢复。
- **Skills / Plugins / Memory**：Skills 是按需加载的说明与流程（`SKILL.md`）；Plugins 打包技能、hooks 与 MCP 服务器（安装后默认停用，需显式启用）；Plugins 页顶部有「Agent 插件」与「IDE 扩展」两个一级标签：IDE 扩展导入/启用 VS Code 兼容扩展（`.vsix` 或目录，独立存储在 `<配置目录>/extensions`，新装默认停用；JS/TS 在惰性启动的独立 Node/Bun 子进程运行，需本机安装 Node.js 或 Bun，内置常用 `vscode` API shim；点击列表条目在主列打开详情标签页）；Memory 查看并编辑工作区 `.tea/MEMORY.md`。**文本选区**：拖拽选中聊天/任意界面文本后显示浮动操作条（引用 / 旁问）；在**高亮文本上单击鼠标右键**弹出上下文菜单：**加入对话**（引用到主输入框）、**复制**（写入剪贴板）、**旁问**（在旁问面板引用该文本提问）。安全审计门禁同样是可选插件（`tea-audit`，独立 Rust crate + 提示词 + skill 托管在本 GitHub 仓库 `plugins/tea-audit/`，**不编入 Tea 主程序**）：**默认不安装、不启用**，需在「设置 → Plugins → Security audit plugin」卡片里点 **Install audit plugin**（下载源码并用本机 cargo 编译引擎）再 **Enable audit**（风险：插件含攻击命令样例，杀毒软件可能误报删除，2026-12-29 已发生 `Backdoor/Meterpreter.bd` 误报；启用后第三方制品内容会交给模型审计并可能阻止安装）。技能仓库与插件仓库**分开管理、互不影响**：在 Skills 面板（或「设置 → Skills」）点「Skill repositories / 技能仓库」接入只供 Skills 目录使用的技能仓库；在 Plugins 面板（或「设置 → Plugins」）点「Plugin repositories / 插件仓库」接入只供 Plugins 目录使用的插件仓库，同一个仓库地址可分别在两个作用域各接入一次。远程仓库只需填 GitHub 地址（`https://github.com/owner/repo` 或 `owner/repo`）即可接入，**不会 git clone，也不会下载整个仓库**：Tea 通过 GitHub API 按需惰性拉取轻量元数据（列表与描述，缓存在 `~/.tea/sources-meta/`），只有安装某个技能或插件时才下载所选条目的文件；也支持接入本地文件夹（原地扫描）。所有已安装的技能与插件（包括来自 Claude Code / Codex / DeepSeek 目录或连接仓库的条目）卡片上都有「移除」按钮：Tea 自己目录下的副本会从磁盘删除；外部目录的条目只会从 Tea 隐藏（记录在 `~/.tea/hidden_config.json`），不会删除 `~/.claude`、`~/.codex` 等目录中的源文件，重新安装可恢复显示。
- **Source Control / 改动审阅**：作用域 `AI 改动`（默认）/ Working / Staged / Branch。**AI 改动**列出本会话 AI 改过的文件（工具标签 + 路径 + 待确认，不依赖 git、新文件也可见）；点击打开全宽**双边对比**标签页（Before | After 两栏、行号、`+N/-M`、增删着色），顶部有「确认修改」（写入 `change/accepted`）与「撤销修改」按钮。撤销会回到本会话 AI 第一次改该文件之前（新建的文件则删除），同一文件的多次编辑在列表中显示为一项。命令改过的文件也会列出，可以确认，但不能撤销。文件里还有不是 AI 做的改动或编辑器里有未保存文字时会先询问；被替换的版本保存在 `.tea/artifacts/`。
- **聊天面板停靠**：拖动聊天顶栏最左的 20px 把手（或右键 → 停靠菜单）可把聊天停靠在 主区域（默认）/ 侧边栏（上下分区，可拖分隔缝，双击复位）/ 浮动窗口（可移动、可缩放）；布局记在 `ui_config.json`。
- **本机 CLI 订阅**：设置 → 模型与 API → **Local CLI subscriptions** 检测本机 Claude Code / Codex CLI（版本 + 是否已登录，只探测状态、不读取令牌）；「New session with …」打开 Agents 新建表单并预选对应 provider，直接复用用户已登录的 CLI 订阅（不消耗 API Key）。
- **命令面板**：`Ctrl+Shift+P` 打开（输入即过滤，↑↓ 选择，Enter 执行，Esc 关闭）：跳转 9 个视图、打开设置页 / 对话框、新建对话、切换侧边栏、循环主题、调试窗口、外部终端、压缩上下文、聊天停靠；上下文弹层里另有会话**用量环图**（输入 / 缓存读 / 缓存写 / 输出 + 缓存命中率）。
- **终端**：`运行 → 打开外部终端`（Ctrl + 反引号键，或 `Alt+F12`）在系统终端中打开工作区目录；Tea 不内嵌终端。
- **MCP 服务**：在 `设置 → MCP 服务` 管理 MCP 服务器：手动添加 / 编辑 / 删除 / 启用禁用 / 连接测试（显示工具列表）；列出受信任项目与启用插件贡献的只读 MCP；市场页可选择 Claude Code / Codex / DeepSeek 生态浏览并一键安装（仅按需拉取轻量元数据并缓存，不克隆整个仓库；需要的环境变量以密码框填写）。配置保存在独立的 `~/.tea/mcp_config.toml`（顶层 `[[servers]]`）。
- **调试（DAP）**：独立调试窗口设置 Program / Args / Adapter（留空自动推断：Python → debugpy，Rust / C / C++ → lldb-dap）与「启动时暂停」；支持断点（条件、命中次数、日志点）、单步、调用栈、Locals、Evaluate 与 Watch 监视表达式。
- **审批**：需要确认的工具调用会弹出审批框（工具、动作、资源、原因、预览、**风险徽标** 低 / 中 / 高 / 严重，以及 write / edit / apply_patch 的统一 **Diff 预览**）：拒绝、带反馈拒绝、允许一次、本会话允许、总是允许。审批门禁是阻塞的（fail-closed）；持久授权与 taint 状态可在 `设置 → 工作区信任` 中查看、逐项撤销或清空。
- **授权能维持多久**：涉及密钥、工作区外路径或动态拼接的命令只能「允许一次」。`cargo test`、`npm test`、`pytest`、`make`、`go test`、`node x.js` 等会运行仓库代码的命令最多「本会话允许」，因为以后同一条命令跑的可能是另一份代码；此时「总是允许」不可选。
- **密钥文件**：`rg`、`grep -r` 等命令的搜索范围里有 `.env`、私钥这类文件时会先询问。内置 `grep` 工具则跳过它们，并在结果末尾列出跳过了哪些；把文件直接写进 `path` 才会申请读取。
- **文件编码**：Tea 新建的文件都是 UTF-8。项目里已有的 GBK、GB18030、UTF-16（有没有开头的标记都行）、UTF-32、Big5、Shift_JIS、EBCDIC 等文件会自动识别，可以读取、搜索和修改，保存时保持原来的编码。`AGENTS.md`、`CLAUDE.md`、`SKILL.md` 和 `.tea/MEMORY.md` 也一样。新内容里有这种编码写不出的字符时会报错，不会悄悄替换。只有几个字的文件偶尔会认错，读出来是乱码时告诉 Tea 它是什么编码（如“这个文件是 Big5”），Tea 会记住到会话结束。要转成 UTF-8，或新建其他编码的文件（如 GBK 的 `.bat`），直接告诉 Tea 即可。EBCDIC 有很多种代码页，彼此只差几个符号，文件里看不出是哪一种，Tea 会先猜一种并说明；`[ ] ^ !` 这类符号不对时，告诉 Tea 是哪一种（如“IBM037”）。DOS 代码页（如 `cp437`）、各国的 EBCDIC、Johab、EUC-TW、HZ、ISO-2022-KR 和 UTF-7 也都支持，但不会自动识别，需要你说出名字。不支持 ISO-2022-CN、Shift_JIS-2004、EUC-JIS-2004 和 T.61，EUC-TW 只支持常用的第一字面。有些文件没有搜索，是因为编码认不出来或大于 4 MB，它们会列在搜索结果末尾。
- **会话操作**：点击活动栏的 Chats（对话气泡）图标打开全侧边栏聊天记录管理器；点击「新建对话」创建新对话，点击会话行切换/恢复对话（运行中的对话继续在后台进行），点击行尾「…」或右键可恢复 / Fork / Rewind / 复制 session id / 删除会话。

## 3. 权限模式、推理强度与步骤超时

### 权限模式（permission modes）

输入框底部的盾牌 chip 显示当前模式，点击即可切换；输入框聚焦时按 `Shift+Tab` 按顺序循环：只读 → 智能授权 → 完全访问 → 只读。切换立即作用于当前会话并持久化。

| 模式 | 界面名称 | 行为 |
| --- | --- | --- |
| `read-only` | 只读（Read only） | 只读取文件；编辑与命令被阻止或需要审批 |
| `workspace-write` | 智能授权（Smart authorization，默认） | 自动执行低风险操作；高风险操作先询问 |
| `full-access` | 完全访问（Full access） | 不经询问即可编辑文件与运行命令 |

- 桌面端与 CLI 默认都是 `workspace-write`（智能授权）：`te run` / `te tui` / `te rpc` / `te task` 的 `--policy-mode` 默认 `workspace-write`；完全访问必须显式传 `--policy-mode full-access`（无头自动化 / 评测需要完全访问时也应显式传入）。
- 项目 `.tea/tea_config.toml` 中的 `[[permissions]]`（allow / ask / deny）规则与工作区信任一起生效。
- **工作区信任**：在 `设置 → 工作区信任`（或 `文件 → 工作区信任与配置…`）中信任工作区，或运行 `te trust allow`；未信任时项目配置不会被加载。该页面还列出会话安全区（taint 来源与清除）与持久授权列表。Rust 项目的语言服务器（rust-analyzer）也只在受信任的工作区启动，因为 `rust-toolchain.toml`、`.cargo/config.toml` 与 `rust-project.json` 能指定它要运行的程序；Tea 修改这几个文件前会先询问。启动后它不运行 `build.rs`、过程宏与 `cargo check`，这些检查由需要审批的 `verify` 完成。
- **授权范围**：`web_fetch` 的授权按站点（协议、域名、端口）记住；网页跳转到其他站点时不会自动跟过去，模型要用新地址再请求一次。`plugin_market` 的授权只覆盖查找与浏览，安装、启用、移除每次都询问。手写的 `[[permissions]]` 规则仍可一次放行整个工具（`action = "tool.web_fetch"`，`resource = "*"`）。
- **不可信内容（taint）**：网页、MCP 结果，以及含有疑似指令的文件、搜索结果、命令输出和子代理回答，都会让会话进入 taint 状态。之后写文件、运行命令、安装插件、操作电脑等调用都要逐次确认（完全访问除外）。

### 推理强度（Reasoning effort）

在模型选择弹层（输入框底部的模型 chip）或 `设置 → 智能体与会话` 中设置；修改会实时发送给 sidecar，对后续回合生效（运行中的回合沿用开始时的设置）。

- 可选值：`default`（空，交给服务商默认）、`off`（`none` 同义），以及挡位 `minimal` / `low` / `medium` / `high` / `xhigh` / `max` / `ultra` / `ultrahigh`。
- 挡位列表优先取所选模型在本机 Codex 模型目录（`commandcode-models.json` / `models_cache.json` / `models.json`，或 Codex `config.toml` 中的 `model_catalog_json`）里的 `supported_reasoning_levels`；未知模型回退到上面这组内置挡位；已保存但不在列表中的挡位也会追加显示。
- 标签固定为英文小写挡位名（`default`、`low`、`high`、`max` 等），与发送给服务商的取值一致。
- Anthropic 端点：Claude 4.6 及以后的模型用 `output_config.effort`，更早的模型用 `thinking.budget_tokens`；无法关闭思考的模型（如 Claude 5.6 系列）把 `off` 当作 `low`。OpenAI-compatible 端点原样透传 `reasoning_effort`。

### 步骤超时（Step timeout）与其他会话设置

- **步骤超时**：`设置 → 智能体与会话 → 步骤超时`，单位秒，**默认 300**，`0` = 不限，上限 3600。数字框可直接输入精确秒数（不可拖动数字调整）；下方提供带时间刻度（不限制 / 30s / 1m / 2m / 5m / 10m / 30m / 1h）的滑条，拖动或点击刻度即可调整并显示当前值。单个工具步骤超过该时长会被中断，并把带部分输出的超时结果返回给模型，由模型决定继续等待、读取更多输出或跳过。报告超时的写入不会再落盘；已经开始写的会写完，并返回真实结果。修改对下一回合生效。CLI 对应 `--step-timeout`（不传时同为 300 秒）。
- **先规划再执行（plan_first）/ 停止前验证（verify_gate）**：Plan **默认关闭**（可在 `tea_config.toml` 设 `plan_first = true` 或在桌面设置勾选开启；开启后先由 planner 生成 Done 清单再执行，跳过首轮之外简单后续）；Verify 默认开启，在改动文件后自动运行探测到的构建 / 测试计划，失败输出回灌模型继续修。命令（包括 `verify` 里自选的命令和 `git mv`）、后台任务和 MCP 工具改的源码也要验证；只有项目自带的检查决定本回合是否通过验证。相同调用在没有任何变化时从第 3 次起提醒、第 5 次起拦截。
- **上下文窗口（Context window）**：可选，按 token 覆盖模型默认窗口，启用证据保留压缩。Claude 4.6 及以后的模型默认 1,000,000，更早的 200,000；设小一些会更早压缩，每次请求也更便宜。输入框的上下文弹层中可随时「立即压缩」（Compact now）：空闲时立即压缩，运行中则在回合结束时压缩；压缩期间可以点「停止」取消。一个会话只有一个持续更新的摘要（checkpoint），正在处理的请求原样保留。请求过长被服务商拒绝时会自动压缩并重试（最多 3 次）。

### PTC 模式（Programmatic Tool Calling）

- **开启方式**：桌面 `设置 → 智能体与会话 → PTC mode` 复选框（新会话生效；已连接时实时发送 `set_ptc_mode` 对后续回合生效）、CLI `--ptc`（`te run / te rpc / te tui / te task dispatch|steer`）、或 `tea_config.toml` 的 `[ptc] enabled = true`；`te rpc` 也支持 `set_ptc_mode` 实时切换，`get_state.ptc_mode` 报告当前状态。
- **模型看到什么**：只有 `run_code` 一个直接工具 + 系统提示中按已注册工具自动生成的 TypeScript SDK（`tools.read: (args: {...}) => Promise<string>` 等；按名排序、确定性；不含工作区路径，缓存友好）。其它工具名在 PTC 模式下直接调用会被拒绝并提示改用 `tools.<name>(args)`。
- **程序怎么写**：`run_code` 两个必填参数 `code`（async 函数体，支持顶层 `await` / `return`；JavaScript 或可擦除语法的 TypeScript——类型注解、interface、type、泛型、`as`、`satisfies`、`!` 会被剥掉；不支持 `import/export`）与 `description`（调用标签）。程序里 `await tools.<name>(args)` 调用工具：成功得到工具文本结果，失败 / 被拒绝以 `ToolCallError`（`toolName`、`message`）reject，可 `try/catch`。只有传给 `inspect(...)` / `console.log(...)` 的值和 `return` 的值会回到模型上下文，中间结果留在程序内。`Promise.all` 可让只读并行安全调用真正并发（上限 `max_parallel`），修改类调用按提交顺序独占执行。
- **权限与安全**：运行环境是纯 Rust 嵌入式引擎（Boa 0.22 + oxc 0.164），不依赖 Node / Python；程序本身没有文件、网络或子进程能力，一切副作用只能通过 `tools.*` 回到内核，逐个走与原生工具相同的策略 / 审批 / hooks / taint 管线（子调用 id `<parent>:ptc:<n>`；`policy/decision`、`approval/*`、`hooks` 事件照常产生；记录 `ptc/started`、`ptc/dispatch_start`、`ptc/dispatch`、`ptc/finished` 事件——CLI `--json`、桌面 Events 面板、导出 HTML 均可看到，失败的子调用在桌面时间线显示通知）。子调用读到注入内容或外部内容会触发 taint（跨轮持久），后续副作用子调用升级为一次性审批；程序输出含不可信内容时包 `<<<EXTERNAL_CONTENT>>>` 信封；子调用修改的文件聚合进外层 `run_code` 的 `changed_paths`（`file/changed`、范围审计、LSP 诊断、验证门禁照常生效）；`computer` 截图会附到 `run_code` 结果。
- **限制（默认）**：单程序 120 s（含工具调用与审批等待）、200 次工具调用、8 路并行、24 000 字符输出。可用 `[ptc]` 调整：`enabled`、`timeout_ms`（1 000–600 000）、`max_subcalls`（1–10 000）、`max_parallel`（1–64）、`max_output_chars`（256–1 000 000）。子代理仍使用原生工具模式。

### 文件布局与命名规范（Layout convention）

- **作用（默认 `enforce`）**：让模型新建的文件放对地方，名字看得出内容。写入前，内核对照**项目现有的文件夹和文件名**检查；不合适就拒绝，并给出可以照抄的路径：``[layout] blocked: … Suggested path: `src/helper.rs`.``。没有固定的白名单，正常的文件名不会被拦。已有的文件从不检查、改名或删除。
- **位置**（有 `Cargo.toml`、`package.json`、`pyproject.toml`、`go.mod`、`pom.xml` 等清单文件的文件夹算项目；子文件夹里有自己的清单时，按独立的包检查）：
  - 源码进源码文件夹（`src/`、`lib/`、`app/` 或 Python 包），测试、文档、脚本、数据、图片进各自的文件夹。项目已有 `doc/` 或 `spec/` 就用它，没有时才用 `docs/`、`tests/` 这些默认名。
  - 顶层只放入口、配置和常见文档（`README`、`CHANGELOG`、`AGENTS.md` 等）。源码本来就放在顶层的小项目可以继续这样放。
  - 不为同一用途再建一个文件夹：已有 `tests/` 就不建 `test/`，已有 `utils/` 就不建 `helpers/`。
- **名字**：
  - 看不出内容的名字：`untitled.rs`、`foo.ts`、`a.py`、`test1.py`、`utils2.ts`、`新建文本文档.txt`；
  - 用副本代替修改：旁边已有 `parser.rs`，又新建 `parser_new.rs`、`parser2.rs` 或 `parser - 副本.rs`；
  - 临时文件（`*.tmp`、`*.bak`、`*.log`，顶层的 `debug_*.py`、`output.txt` 等）只能放进 `.tea/scratch/`；
  - 写法和旁边的文件不同（旁边都是 `UserCard.tsx`，却新建 `user-menu.tsx`）、语言不认的名字（Python 无法导入的 `order-items/`、pytest 找不到的 `LoaderTest.py`）、Windows 存不了的名字（`aux.rs`）。中文文件名可以用。
- **例外**：你在消息里写出的文件直接放行（只写了文件名时，位置仍要合适）。被拒绝后，模型再次发出同一个调用也会放行，并在结果里注明，因为有些工具要求特定的路径；项目有 `.tea/layout.toml` 时以它为准，不这样放行。没有清单文件的普通文件夹只检查名字。`examples/`、`fixtures/`、`data/` 等文件夹里的名字不限；`.` 开头的文件夹和 `target/`、`node_modules/` 等生成的文件夹不检查。
- **`.tea/layout.toml`（项目级，工作区信任后生效）**：`mode = "enforce" | "fix" | "warn" | "off"`、`language = "auto" | "rust" | "python" | "typescript" | "go" | "c" | "cpp" | "generic"`、`scratch_dir = ".tea/scratch"`、`[dirs]`（覆盖 `src/tests/docs/scripts/examples/benches/fixtures/assets/config/data` 路径）、`[allow] root_files/root_dirs`、`[ignore] paths = ["vendor/**", "*.snap"]`。用户级默认在 `~/.tea/tea_config.toml` 的 `[layout]`（`mode`、`auto_clean_scratch`）。文件写错或工作区未信任时整份不生效，`te` 启动时会警告，桌面端的 `设置 → 工作区信任` 里会列出，拒绝的理由里也会说明原因（如第几行写错）。
- **模式**：`enforce`（默认，拒绝 + 给出 `Suggested path`；`--layout-mode`/`set_layout_mode`/桌面设置可切）、`fix`（自动把新文件写到规范路径，结果注明 `[layout] wrote … (moved from …)`，事件 `layout/fixed`）、`warn`（不拦，结果附 `[layout] note …`，事件 `layout/violation`）、`off`（关闭检查且不注入提示段）。修改对后续回合生效。
- **命令新建的文件**：`shell`、`verify`、`run_code` 和 MCP 工具可以直接写文件，所以等它们结束后再检查新出现的文件。不合适的列在工具结果里（`[layout] note: a command created files …`，事件 `layout/suspicious`），**不会删除**。
- **agent 文件账本**：模型通过工具/自动修正新建的文件记入 `.tea/agent-files.jsonl`（path/tool/call_id/session/kind/sha256）；桌面文件树对 agent 创建的文件显示主色圆点（悬停「由 agent 创建」），AI 改动列表对新建文件标 `new file`；`te layout clean` 只删除内容仍与记录哈希一致、未被你修改过的 agent 文件（默认 dry-run，`--yes` 才删），以及 `.tea/scratch/` 草稿；**用户自己的文件永不动**。
- **CLI**：`te layout show [--json]`（生效的模式、文件夹、放行与忽略列表 + 系统提示段预览）、`te layout check [--json]`（只读：把每个已有文件当作新文件检查一遍，给出建议路径；有发现退出码 1）、`te layout clean [--scratch] [--agent-files] [--yes] [--json]`。
- **桌面**：设置 → 智能体与会话（含新会话设置浮窗）→「Layout」卡片：`跟随配置（默认）/强制执行/仅警告/自动修正/关闭`（持久化；已连接时实时 `set_layout_mode` 对后续回合生效）。

## 4. 设置中心

`Ctrl+,` / `Ctrl+Alt+S` 或 `文件 → 设置…` 打开设置。设置是一个独立的固定尺寸顶层窗口（与主窗口并列，可拖动标题栏自由移动，但不可通过边缘拖动改变大小/最大化；点击主窗口或设置窗口即可各自置前），`Esc` 或返回关闭。左侧导航按偏好设置分组：

- **通用（General）**
  - **外观与语言**：四套主题（Light / Cream / Green / Black）与 7 种界面语言（简体中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch）。
  - **模型与 API**：服务商预设一键配置——**DeepSeek**（`https://api.deepseek.com`，默认模型 `deepseek-flash`，可选 `deepseek-v4-pro`）、**Anthropic (Claude)**、**OpenAI**、**OpenRouter**、**Command Code**，以及 **自定义服务商（Custom provider）** 完整编辑器（wire 格式、Base URL、认证方式、默认模型、模型列表）。输入 API Key 即可创建或更新 profile，Key 以掩码显示（Windows 上 DPAPI 加密保存并带 `dpapi:v1:` 前缀，Unix 以 0600 保存，旧明文条目在加载时立即原子重写为 `dpapi:v1:` 密文；Unix 保持明文 JSON、仅 0600 权限）；可在 `tea_config.toml` 设置 `encrypt_secrets = false` 或环境变量 `TEA_SECRETS=plaintext` 显式关闭加密（明文保存并一次性警告，风险自担；DPAPI 仅保护静态文件，不防同用户恶意进程），还可从端点获取模型列表。公网端点只允许 HTTPS，明文 HTTP 仅限本机 / 私网地址。
  - **智能体与会话**：策略（权限模式）、Plan / Verify 开关、推理强度、步骤超时、上下文窗口、服务商与模型、会话默认设置。
  - **提示词**：保存可复用的提示词模板，点击即可插入输入框。
- **工具（Tools）**
  - **技能（Skills）**：已安装列表、内置目录、技能仓库（页顶「Skill repositories」只管理 skill 仓库）及详情。
  - **插件（Plugins）**：已安装列表、内置目录、插件仓库（页顶「Plugin repositories」只管理 plugin 仓库）及详情。页顶**安全审计插件（tea-audit）卡片**是审计门禁的显式开关（审计引擎不编入 Tea，默认不安装、不启用）：**Install audit plugin** 从 GitHub 仓库按需下载 `plugins/tea-audit/` 源码并用本机 `cargo` 编译独立引擎 `bin/tea-audit-plugin[.exe]`（需要 Rust 工具链；安装后默认停用）；**Enable audit / Disable audit** 显式启用/停用门禁；**Remove audit plugin** 移除；若源码经其它途径安装尚无引擎，卡片会显示 **Build audit plugin** 补编译。卡片始终展示启用风险：审计提示词/技能含真实攻击命令样例（杀毒软件可能误报删除，如 2026-12-29 的 `Backdoor/Meterpreter.bd`）；启用后第三方制品内容会发送给当前配置的模型审计，审计未通过会阻止安装，直到你信任该版本。
  - **MCP 服务（MCP services）**：已安装 MCP 服务器（用户 / 受信任项目 / 启用插件）的增删改查与启用/禁用、连接测试（显示工具列表），以及 Claude Code / Codex / DeepSeek MCP 市场。
  - **Agents**：本机检测到的编程智能体、详情与 ACP 就绪状态。
- **数据（Data）**
  - **用量与运行（Usage & runtime）**：服务商余额/用量与当前会话运行状态。
  - **工作区信任**：信任状态与生效配置，以及会话安全区（taint 来源与清除、持久授权列表与撤销）。
  - **调用追踪（Agent Trace）**：Tea 每次模型调用（主对话 / planner / verifier / 压缩摘要 / 子代理 / 旁问 / 其他）都记录在会话目录的 `trace.jsonl`（默认开启、完整保真、无大小上限；删除会话时一并删除；设置环境变量 `TEA_TRACE=0` 可关闭 Tea 自身记录）；此外本地回环捕获代理（默认开启，本页开关控制启停）把 Tea 启动的 Claude Code 与 Codex 请求经 `127.0.0.1:<port>` 转发并记录（捕获文件 `<配置目录>/agent-trace/captured-<route>.jsonl` 持续保留直到手动删除，不随会话删除）。本页含捕获代理开关、运行状态（端口 / 路由 URL / 错误）和 **Open Agent Trace window** 按钮：打开独立的「调用追踪」窗口（非调试窗口），可按来源（Tea 会话 / Claude Code / Codex / 捕获记录）筛选会话、按角色和关键字搜索，并查看每条记录的完整内容（用户输入、实际请求的 system prompt / 消息列表 / 工具定义 / 参数、思考与 signature、回答、工具调用、工具结果、finish_reason、usage），只读、可选中复制。
- **Tea**
  - **关于 Tea（About Tea）**：应用版本、平台、配置目录 `~/.tea`（`Config dir`）与 sidecar 二进制路径。

> 桌面端不提供离线 mock：首次使用若没有任何可用服务商，会提示先配置一个预设或自定义服务商；也可以提前在环境变量里设置 `DEEPSEEK_API_KEY`（或 `ANTHROPIC_API_KEY` / `TEA_API_KEY`）。

## 5. 快捷键

以下为 Tea 当前实现的全部快捷键，与 `ui::handle_shortcuts` 和菜单标注保持一致。macOS 上 `Ctrl` 在菜单中显示为 `⌘`；`Ctrl+Tab` / `Ctrl+Shift+Tab` 例外——在 macOS 上也接受物理 `Ctrl` 键（`⌘+Tab` 留给系统应用切换器）。

| 快捷键 | 作用 |
| --- | --- |
| `Ctrl+P` | 转到文件（标题栏搜索，文件范围） |
| `Ctrl+Shift+O` | 转到符号 |
| `Ctrl+Shift+F` | 在文件中查找（内容搜索；等同 编辑 → 在文件中查找） |
| `Ctrl+Shift+P` | 打开命令面板 |
| `Ctrl+Shift+M` | 打开 / 关闭「问题」（Problems）对话框 |
| `Ctrl+Shift+E` / `Alt+1` | 打开 Files 视图 |
| `Ctrl+B` | 切换侧边栏 |
| `Ctrl+N` | 新建对话 |
| `Ctrl+W` | 关闭当前标签页（不会关闭聊天标签） |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | 下一个 / 上一个标签页（循环；macOS 用物理 Ctrl） |
| `Ctrl+S` | 保存当前文件 |
| `Ctrl+反引号` / `Alt+F12` | 在外部终端打开工作区 |
| `Ctrl+,` / `Ctrl+Alt+S` | 打开 / 关闭设置（切换） |
| `Ctrl+Shift+B` / `Ctrl+F9` | 编译（运行 → 编译） |
| `Shift+F10` | 运行项目（运行 → 运行） |
| `F5` / `F9` | 启动 / 继续调试 |
| `Shift+F5` / `Ctrl+F2` | 停止调试 |
| `F10` / `F8` | 单步跳过（Step Over） |
| `F11` / `F7` | 单步进入（Step Into） |
| `Shift+F11` / `Shift+F8` | 单步跳出（Step Out） |
| `Ctrl+Z` | 撤销 |
| `Ctrl+Y` / `Ctrl+Shift+Z` | 重做 |
| `Ctrl+X` / `Ctrl+C` / `Ctrl+V` / `Ctrl+A` | 剪切 / 复制 / 粘贴 / 全选 |
| `Enter` | 发送消息（输入框内） |
| `Shift+Enter` | 输入框内换行 |
| `↑` / `↓` | 回填输入历史（↑ 从单行输入开始；最多 200 条） |
| `Shift+Tab` | 输入框聚焦时循环切换权限模式：只读 → 智能授权 → 完全访问 → 只读 |
| `Esc` | 关闭弹层 / 浮窗 / 对话框；停止运行中的回合；或立即发送排队消息 |
| `↑` / `↓` / `Enter` / `Esc` | 标题栏搜索框内：选择 / 打开 / 清空并关闭 |

外部终端快捷键为 Ctrl + `（反引号键），别名 Alt+F12。

说明：

- 阻塞性模态（审批弹窗、未保存关闭确认）打开时，除 `Esc` 外全部全局快捷键暂停。
- `Esc` 按优先级逐层处理：取消未保存关闭确认 → Task diff / Steer / 服务商编辑 / Item / Fork-Rewind / 提示词编辑 → 技能或插件详情 → 标题栏菜单 → 小对话框（问题、事件与输出、新会话设置、信任、Host）→ 帮助文档 / 设置浮窗 → 输入框弹层；都没有打开时，若回合正在运行则停止回合，否则立即发送队列中的下一条消息。搜索框聚焦时 `Esc` 归搜索框（清空并关闭下拉），不被全局快捷键抢先消费。
- **未绑定快捷键的功能**：Tea 没有文件内查找 / 替换、跳转行、多光标、切换注释、快速修复、重命名、代码补全、删除行、`Ctrl+K` 组合键等功能，因此 `Ctrl+F`、`Ctrl+H`、`Ctrl+G`、`Ctrl+Shift+P`、`Ctrl+Shift+A`、`Ctrl+D`、`Ctrl+/`、`Alt+Enter`、`Shift+F6`、`F2`、`Ctrl+Space`、`Ctrl+Shift+K`、`Ctrl+K` 均**未绑定**，保留按键原本的含义。`运行 → 测试`、`打开调试窗口`、`事件与输出…` 以及「帮助」菜单项也没有快捷键。
- 修饰键要求严格匹配：`Ctrl+B` 与 `Ctrl+Shift+B`、`F5` 与 `Shift+F5`、`F10` 与 `Shift+F10`、`Ctrl+Tab` 与 `Ctrl+Shift+Tab` 互不触发。

## 6. CLI 命令（te）

`te` 是内核的命令行入口；桌面端同样是通过启动 `te rpc` sidecar 来工作的。每个子命令都支持 `te <命令> --help` 查看完整参数，`te --help` 列出全部子命令。

### 6.1 服务商与 API Key

`--provider` 可选：`mock`、`deepseek`、`openai-compatible`（别名 `openai`）、`anthropic`（别名 `claude`）。未指定 `--provider` 且配置未设置时回退到 `mock`（离线、不需要 Key）。

| 环境变量 | 说明 |
| --- | --- |
| `TEA_API_KEY` | 通用 API Key（优先级最高） |
| `DEEPSEEK_API_KEY` / `OPENAI_API_KEY` | DeepSeek / OpenAI-compatible 端点的 Key |
| `ANTHROPIC_API_KEY` | Anthropic Messages API 的 Key |
| `TEA_BASE_URL` | OpenAI-compatible / DeepSeek 端点（默认 `https://api.deepseek.com`） |
| `TEA_ANTHROPIC_BASE_URL` | Anthropic 端点（默认 `https://api.anthropic.com`） |
| `TEA_ANTHROPIC_AUTH` | 设为 `bearer` 时 Anthropic 端点改用 `Authorization: Bearer` |
| `TEA_MODEL` | 未传 `--model` 时的默认模型 |
| `TEA_CONFIG_DIR` | Tea 主目录（配置 + 会话记录），默认 `~/.tea`（旧版 `%APPDATA%\tea` 或 `~/.config/tea` 会在首次使用时自动迁移缺失项）；设置后不再读写 `~/.tea` |
| `TEA_HOME` | 自定义用户主目录（实际使用 `$TEA_HOME/.tea`，主要用于测试 / 隔离）；设置后不做旧目录迁移 |
| `TEA_BIN` | 桌面端查找 `te` sidecar 的显式路径 |
| `TEA_TUI_PLAIN` | 设置后强制 `te tui` 走行式回退（非全屏） |
| `TEA_DAP_ADAPTER` | 调试适配器命令（覆盖按扩展名自动推断） |
| `TEA_LSP_CMD` | 覆盖 LSP 诊断命令 |
| `TEA_SANDBOX` | 限制命令能写入哪些位置。不设置时：Linux 用 `bubblewrap`，没有则用 Landlock（需要内核 5.19 以上）；macOS 用 Seatbelt；Windows 不限制。可设为 `bwrap`、`landlock`、`seatbelt`、`lowbox`（Windows 低完整性写沙箱）或 `none`（不限制）。能写的位置：工作区（在 git 仓库里时是整个仓库）、临时目录、`CARGO_TARGET_DIR`。当前状态见 `te doctor` |
| `TEA_WEB_FETCH_ALLOW_PRIVATE` | 设为 `1` 允许 `web_fetch` 访问私网 / 回环地址 |
| `TEA_CLAUDE_BIN` / `TEA_CODEX_BIN` | 指定 Claude Code / Codex CLI 可执行文件路径（默认从 PATH 查找） |
| `TEA_ACP_BIN_<AGENT_ID>` | 指定某个 ACP 目录 Agent 的可执行文件（如 `TEA_ACP_BIN_GEMINI`） |

默认模型：DeepSeek `deepseek-flash`，Anthropic `claude-sonnet-5-6`，mock `mock`。

### 6.2 子命令一览

| 命令 | 说明 |
| --- | --- |
| `te run --task <文本>` | 无头运行单个任务；`--json` 输出 NDJSON 事件；正常结束退出码 0，其他结果 1，出错 2 |
| `te rpc` | stdin / stdout JSONL RPC 服务（桌面端与 IDE 集成入口） |
| `te tui` | 交互式终端会话（全屏 TUI；非 TTY 或设置了 `TEA_TUI_PLAIN` 时回退为行式） |
| `te sessions list / show / fork / rewind / export / search / delete / gc` | 查看、分支、回溯、导出（单文件离线 HTML）、全文搜索（纯 Rust 索引）、登记删除与 tombstone 收尾 |
| `te team status / board / members / tasks / task … / message / inbox / member-read / setup / mcp` | 共享 Agent Team 板（任务、成员状态、消息；`--json`、`--as-member`；`setup` 打印给任意 MCP 客户端的接入片段） |
| `te audit status / list / revoke / trust / rescan / scan` | 第三方 skill/plugin/MCP 审计台账与门禁（`rescan` 重新审计，`trust` 记信任，`scan` 仅确定性扫描）；`status` 报告可选插件 `tea-audit` 状态（`not-installed` / `disabled` / `enabled`），自动门禁仅在插件安装并启用后生效 |
| `te cua apps / windows / screenshot / tree / click / type / key / scroll / drag / move / show / activate / launch` | 直接桌面控制（基于 `tea-cua` 后端，供 UI 测试/自动化）：枚举窗口、截图 PNG、UIA 树、键鼠输入；默认窗口消息，`--system` 用真实 SendInput（对 egui/winit 窗口需 `--system`）。截图只含窗口内容，不含标题栏和边框；大窗口的截图会缩小，点击坐标按截图里的位置写，Tea 换算成窗口里的位置 |
| `te layout show [--json]` / `check [--json]` / `clean [--scratch] [--agent-files] [--yes] [--json]` | 布局与命名规范：`show` 显示生效的模式、文件夹、放行与忽略列表和系统提示段；`check` 只读，把每个已有文件当作新文件检查一遍（建议路径，有发现退出码 1）；`clean` 清理 `.tea/scratch` 与内容未改动的 agent 创建文件（默认 dry-run） |
| `te doctor` | 环境探针：版本、配置目录、信任、权限规则、验证计划、LSP、工具链、API Key、沙箱、MCP、hooks |
| `te models --base-url <URL>` | 列出端点暴露的模型（`--kind openai` 为 OpenAI-compatible，默认；`--kind anthropic` 为 Anthropic） |
| `te provider list / set / remove` | 管理服务商档案（`list [--json]` 只显示掩码 `key_hint` 与 `key_protected`，绝不打印原始 Key；`set --name <NAME> [--api-key <KEY>\|-] [--api-key-stdin] [--id <ID>] [--kind openai\|anthropic] [--base-url <URL>] [--auth x-api-key\|bearer] [--model <MODEL>] [--json]`，Key 解析顺序：`--api-key` → `--api-key-stdin` → `TEA_API_KEY` → 非终端 stdin 首行；已有档案（同 `--id` 或同名）留空 Key 保留原 Key；`remove <ID_OR_NAME> [--json]`）；默认 Windows DPAPI 加密（`dpapi:v1:`）、Unix 0600；`encrypt_secrets = false` 或 `TEA_SECRETS=plaintext` 可显式明文保存（stderr 一次性警告，风险自担） |
| `te balance` | 查询服务商账户余额（DeepSeek） |
| `te trust status / allow [PATH] / revoke [PATH]` | 查看、信任或撤销信任工作区 |
| `te approvals list / revoke <编号> / clear` | 查看、撤销或清空持久化「总是允许」授权 |
| `te taint status / clear` | 查看或清除会话的 taint 标记（默认最近更新的会话） |
| `te search files / content / symbols <查询>` | 快速文件、内容（`--regex`、`--case-sensitive`）、符号搜索 |
| `te skills list / search / install / remove` | 管理技能（`install` 支持 `--name` / `--path` / `--url`） |
| `te plugins list / search / install / remove / enable / disable` | 管理插件 |
| `te plugin add / list / remove / marketplace add\|list\|upgrade\|remove` | Codex 兼容的插件 CLI（Claude 写法 `install / uninstall / update` 同样接受）：`marketplace add <owner/repo\|url\|本地目录> [--ref R]` 接入 Claude（`.claude-plugin/marketplace.json`）或 Codex（`.agents/plugins/marketplace.json`）插件市场；与 TUI/REPL 斜杠命令 `/plugin`（别名 `/plugins`）共用实现 |
| `te ext list / search / candidates / install / import / remove / enable / disable / info / activate / run / runtime` | 管理 VS Code 兼容 IDE 扩展（与 Agent 插件分开存储于 `<配置目录>/extensions`，安装后默认停用；`install <目录\|.vsix> [--enable]`、`import <id>` 导入本机 VS Code 扩展、`run <command> [args…]` 在惰性 Node/Bun 扩展宿主执行命令；全局 `--cwd`（别名 `--workspace`）、`--json`） |
| `te sources list / add <目标…> / remove / refresh / catalog` | 管理技能仓库（`--scope skills`）与插件仓库（`--scope plugins`）；`add` 只保存 GitHub 地址或原地扫描本地文件夹（不 clone、不下载整个仓库），安装时才下载所选条目，可一次接多个目标 |
| `te item list / show / create / update / delete` | 管理编排 Items |
| `te task list / show / dispatch / cancel / pause / steer / cleanup / diff / apply` | 管理编排 Tasks（`cancel` / `pause` 对运行中的任务也有效） |
| `te mcp list` | 列出已配置且启用的 MCP 服务器暴露的工具（`--json`） |
| `te mcp servers / add / update / remove / enable / disable / test` | 管理 `mcp_config.toml` 中的 MCP 服务器（增删改查、启用/禁用、单服务器连接测试；`servers --json` 输出元数据且不泄露密钥） |
| `te debug <程序>` | 一次性 DAP 调试（debugpy / lldb-dap） |
| `te ab` | 真实模型 / 弱模型 A/B 基准 |
| `te bus list / status / transcript / tasks / send / inbox / handoff` | Agent 互通总线（`tea-bus`）：列出所有 Agent 的状态 / 当前操作 / 进度 / 任务 / 聊天记录（transcript），发消息、看收件箱、生成 handoff 交接包（`--json`） |

多数命令都接受 `--cwd <目录>`（默认当前目录）；`sessions`、`trust`、`approvals`、`taint`、`mcp`、`item`、`task` 的 `--cwd` 是全局参数。多数输出型命令接受 `--json`。

### 6.3 运行任务、RPC 与 TUI

`te run` 选项：`--provider`、`--model`、`--base-url`、`--task <文本>`（必填）、`--json`、`--events <文件>`（事件日志路径，默认 `~/.tea/projects/<项目键>/sessions/<id>/events.jsonl`；相对路径相对 `--cwd`）、`--temperature <浮点>`、`--max-output-tokens <N>`、`--max-steps <N>`（默认 0 = 不限）、`--step-timeout <秒>`（默认 300；0 = 不限）、`--context-window <tokens>`、`--resume <events.jsonl>`、`--policy-mode <full-access / workspace-write / read-only>`（默认 `workspace-write`；`full-access` 需显式指定，无头自动化需要完全访问时传 `--policy-mode full-access`）、`--no-verify`、`--no-plan`、`--compact-llm`、`--reasoning-effort <挡位>`、`--ptc`（PTC 模式，见 §3）、`--layout-mode <off|warn|enforce|fix>`（布局规范模式，见 §3；默认跟随配置→`enforce`）、`--cwd <目录>`。

`te rpc` 选项：`--provider`、`--model`、`--base-url`、`--policy-mode`（默认 `workspace-write`）、`--context-window`、`--max-steps <N>`（默认 0 = 不限）、`--step-timeout <秒>`（默认 300；0 = 不限）、`--reasoning-effort <挡位>`、`--no-verify`、`--no-plan`、`--ptc`（PTC 模式，可被 `set_ptc_mode` 实时切换）、`--layout-mode <off|warn|enforce|fix>`（布局规范模式，可被 `set_layout_mode` 实时切换）、`--cwd <目录>`、`--resume <会话 id 或 events.jsonl>`。

`te rpc` 协议（严格 JSONL，一行一个完整 JSON，stdout 只输出协议记录）：请求形如 `{"id":"1","type":"prompt","text":"..."}`；响应 `{"type":"response","id":"1","command":"...","success":true,...}`；事件 `{"type":"event","event":{...}}`，另有 `stream_delta`、`approval_request`、`task_update`、`task_delta`。命令（`type` 字段）：`get_state`、`get_events`、`prompt`（可带 `images`）、`compact`、`cancel`、`approval_response`、`user_question_response`、`user_question_cancel`、`consent_response`、`search_sessions`、`team_snapshot`、`team_task_create`、`team_task_update`、`team_task_comment`、`team_message_send`、`team_member_read`、`team_mark_read`、`side_question`（`{text}`，针对主对话的旁问，流式返回 `side_question_delta` 并以 `side_question` 响应 `{answer,cancelled}`；不写主会话日志）、`side_question_cancel`、`side_question_reset`、`set_policy_mode`、`set_reasoning_effort`、`set_max_steps`、`set_step_timeout`、`clear_taint`、`approvals_list`、`approval_revoke`、`item_*`、`task_*`、`shutdown`。事件除 `event` 外另有 `user_question_request`、`consent_request`。 `get_state` 返回显式 `phase`（`idle` / `running` / `waiting_approval` / `waiting_input` / `waiting_consent` / `cancelling`）以及 `pending_approvals` / `pending_questions` / `pending_consents` 快照（审批与提问等待中可查询待处理项并通过 `approval_response` / `user_question_response` / `consent_response` 应答）。

`te tui` 选项：`--provider`、`--model`、`--base-url`、`--policy-mode`（默认 `workspace-write`）、`--context-window`、`--no-verify`、`--no-plan`、`--compact-llm`、`--ptc`（PTC 模式，见 §3）、`--layout-mode <off|warn|enforce|fix>`（布局规范模式，见 §3）、`--cwd`、`--resume <会话 id 或 events.jsonl>`。会话内命令：`/help`、`/status`、`/mode <m>`（查看当前策略模式；模式在启动时由 `--policy-mode` 固定）、`/clear`（全屏 TUI 清屏）、`/plugin ...`（别名 `/plugins`，Claude/Codex 插件命令：`marketplace list|add <owner/repo|url|本地目录>|update|upgrade|remove`、`install|add <plugin>[@marketplace]`、`uninstall|remove`、`enable`、`disable`、`list`、`search`、`help`）、`/quit`。按键：`Enter` 提交、`↑ / ↓` 历史、`PgUp / PgDn` 滚动、`End` 跟随、`Esc` 取消回合、`Ctrl+C` 退出；审批：`o` 允许一次、`s` 本会话允许、`a` 总是允许、`d` 拒绝（可继续输入反馈）、`← / →` 选择、`Enter` 确认。

### 6.4 会话、信任与诊断

- `te sessions list [--json]`：列出 `~/.tea/projects/<项目键>/sessions` 下的会话（tombstone 中的待删会话默认隐藏）（会话 id、事件数、最后序号、最后结果、模型、服务商、首条提示）；旧版 `<工作区>/.tea/sessions` 会话会先尽力迁移到 `~/.tea` 并合并显示（迁移失败则继续就地读取）。
- `te sessions show <会话> [--json]`：显示会话摘要与各类事件计数；`--json` 逐行输出事件 NDJSON。
- `te sessions fork <会话> --upto <SEQ>`：在 `--upto` 处（含）分支出新会话（写入 `~/.tea/projects/<项目键>/sessions/<新 id>/`）。
- `te sessions rewind <会话> --to <SEQ>`：回溯到 `--to`（含）并创建新分支（写入 `~/.tea`）。
- `te sessions export <会话> [--out <文件>]`：导出为单文件、离线、自包含的 HTML 会话报告（默认输出到工作区 `.tea/exports/<会话>.html`）。
- `te sessions search <查询> [--limit 50] [--session <id>] [--fields title,user,assistant,thinking,tool_name,tool_args] [--within] [--stream] [--json]`：使用 `tea-search` 纯 Rust 索引（整词 + bigram/trigram，短语/整词/邻近加权，字符级高亮 span）搜索所有会话事件日志（`~/.tea` 与旧版工作区 `.tea/sessions`）；`--stream` 输出 NDJSON 帧（`session_hits` / `within_session` / `done`），`--json` 命中为旧 `SessionHit` 的超集（含 `score/title/spans/snippet_start/best_match` 等）。
- `te sessions delete <会话> [--timeout <毫秒>] [--no-cascade] [--json]`：先在 `sessions/registry.jsonl` 写 `session/deleting`（tombstone），等待会话写者锁 `.writer.lock`（默认 5000 ms；超时返回 busy 并保留 tombstone），再删除 `~/.tea/projects/<项目键>/sessions/<会话>`（旧版 `<工作区>/.tea/sessions/<会话>` 同步清理），最后 evict 搜索索引并写 `session/deleted`；默认级联释放该会话在 Team 板的任务 owner 并离开成员、取消 orchestrator 中关联任务、清理 `agents-state.json` 中对应条目（`--no-cascade` 跳过）。仅接受单个会话 id；`--json` 输出 `{"ok": true, "session": "<id>", "deleted": "<path>", "reclaimed_bytes": N, "waited_ms": N}`。
- `te sessions gc [--json]`：完成遗留 tombstone 的删除（上次 delete 超时 busy 的情况）。
- `te team status [--json]`、`te team tasks [--status S] [--owner M] [--mine] [--tag T]`、`te team task create|get|update|comment|claim|done`、`te team message <to> <text>`、`te team inbox [--member M]`、`te team member-read <id>`：读写 `~/.tea/projects/<项目键>/team/board.jsonl` 的共享 Team 板（工作区可用 `TEA_TEAM_DIR` 覆盖；CLI 以 `user` 身份操作，`--as-member` 可指定）；`te team setup [--client claude|codex]` 打印接入片段，`te team mcp` 前台运行 Team stdio MCP 桥接（任意 MCP 客户端可配；受 Tea 管理的会话由 capability 自动注入 `tea_team`）。
- `te audit status|list [--verdict V]|revoke <kind> <id>|trust <kind> <id> [--hash H|--path P]|rescan <kind> <id> [--path P] [--no-llm] [--provider ...]|scan --path <dir> [--kind skill|plugin|mcp]`：审计台账 `<配置目录>/audit_config.json` 与门禁；**门禁是可选插件 `tea-audit`**（独立 Rust crate + 提示词 + skill 都在 GitHub 仓库 `plugins/tea-audit/`，不编入 Tea；默认不安装/不启用；在「设置 → Plugins」的 Security audit plugin 卡片或 `te plugins install --name tea-audit`（下载并用本机 cargo 编译引擎）→ `te plugins enable tea-audit` 显式启用；`te audit` 命令同样需要插件已安装/已编译/已启用）：仅当插件已安装、引擎已编译并启用时 `te skills/plugins install`、`te mcp add`、`plugin_market` 与 `skill` 首次加载才自动审计（mock provider 跳过），`safe` 或 `trust` 后免审批，`suspicious/malicious` 阻断并给出原因+证据+可选项；未启用时这些门禁休眠（提示 `audit skipped (tea-audit plugin is not installed/enabled …)`）。`te audit status` 报告插件状态；`scan` / `list` / `trust` 等 `te audit` 子命令需要插件已安装、引擎已编译并启用（否则提示去设置安装）。
- `<会话>` 可以是会话 id、`events.jsonl` 路径或相对路径；按 id 解析时先查 `~/.tea/projects/<项目键>/sessions/<id>`，再查旧版 `<工作区>/.tea/sessions/<id>` 并在首次访问时迁移到 `~/.tea`（`delete` 只接受会话 id）。
- `te doctor`：输出配置目录、是否信任、生效的 provider / model / policy_mode、权限规则与持久授权、verify 命令、角色模型、LSP 与工具链可用性、各 API Key 是否已设置、沙箱后端、MCP 服务器与 hooks 等。
- `te trust status`、`te trust allow [PATH]`、`te trust revoke [PATH]`：管理受信任工作区列表。
- `te approvals list [--json] [--all]`、`te approvals revoke <编号>`、`te approvals clear`：管理持久授权。
- `te taint status [--session <id 或路径>] [--json]`、`te taint clear [--session ...] [--reason <原因>] [--json]`：查看或清除会话 taint。
- `te models --base-url <URL> [--kind openai / anthropic] [--bearer]`：查询端点模型，输出 JSON；`--bearer` 供 Anthropic 风格端点改用 Bearer 认证；Key 取自环境变量。
- `te provider list|set|remove`：在 CLI 管理桌面端/CLI 共用的服务商档案（`providers_config.json`）。`set` 支持 `--api-key`、`--api-key-stdin`、环境变量 `TEA_API_KEY` 或在非终端下由 stdin 首行提供 Key；默认写入即加密（Windows DPAPI `dpapi:v1:`，Unix 0600），读取到手工写入的旧明文条目会在加载时立即原子重写为密文；`list` 只显示掩码 `key_hint` 与是否已加密，绝不回显原始 Key。用户可显式退出加密：在 `<配置目录>/tea_config.toml` 顶层写 `encrypt_secrets = false`，或设环境变量 `TEA_SECRETS=plaintext`（`TEA_SECRETS` 优先；项目配置无法关闭；此时保存为明文并在 stderr 警告一次，风险自担）。DPAPI 只保护静态文件，无法防御以同一登录用户身份运行的恶意程序（它们可调用系统解密 API）。MCP OAuth token 缓存（`mcp-oauth-*.json`）同样在 Windows 上以 `dpapi:v1:` 加密、Unix 0600 保存。
- `te balance [--provider ...] [--base-url ...] [--json]`：查询余额（仅 DeepSeek 返回余额信息）。
- `te mcp list [--json]`：连接已配置且启用的 MCP 服务器并列出其工具；`te mcp servers --json` 列出 config / 受信任项目 / 插件 MCP 元数据，`te mcp test <name> --json` 测试单个服务器（含禁用项）并返回工具列表。
- `te debug <程序> --break <路径:行[,条件]> [--stop-on-entry] [--eval <表达式>] [--args <参数>] [--adapter <命令>] [--timeout-secs 30] [--json]`：一次性 DAP 调试；`--break` 可重复，条件支持表达式、`hit=N`、`log=MSG`。
- `te task dispatch <提示词> [--item <id>] [--item-title <标题>] [--title <标题>] [--wait] [--isolate / --no-isolate] [--provider ...] [--model ...] [--policy-mode <workspace-write|full-access|read-only>（默认 `workspace-write`）] [--no-plan] [--no-verify] [--max-steps N] [--ptc] [--layout-mode <off|warn|enforce|fix>] [--json]`：派发任务；`--wait` 在当前进程跑到完成，否则排队等待桌面端 / RPC 会话处理。
- `te task cancel / pause / cleanup`：在另一窗口或终端暂停、取消或 `cleanup --force`，约 1 秒内停掉运行中的 agent；暂停的任务保留输入。worktree 有未提交文件或其他分支没有的提交时 `cleanup` 拒绝删除，`--force` 强制删除。

### 6.5 示例

```bash
# 环境探针（配置、信任、Key、工具链、沙箱）
te doctor

# 无头运行一次任务（DeepSeek）
export DEEPSEEK_API_KEY=sk-...
te run --provider deepseek --model deepseek-flash --task "修复 src/lib.rs 的测试失败"

# 任意 OpenAI-compatible 端点 + 受限权限 + 30 步预算
te run --provider openai-compatible --base-url http://127.0.0.1:8000 --policy-mode workspace-write --max-steps 30 --task "总结这个仓库"

# 离线 mock（不需要 API Key，适合验证安装）
te run --provider mock --task "hello"

# 继续上次的会话（te run 的 --resume 接收 events.jsonl 路径）
te run --provider deepseek --resume ~/.tea/projects/tea-a1b2c3d4/sessions/ses_abc123/events.jsonl --task "继续修复"

# 交互式终端 / 恢复已有会话
te tui --provider deepseek
te tui --provider deepseek --resume ses_abc123

# 启动 RPC 服务（桌面端用法）并发送一条命令
te rpc --provider deepseek --cwd . --resume ses_abc123 --step-timeout 120
echo '{"id":"1","type":"prompt","text":"列出 src 下的文件"}' | te rpc --provider mock

# 会话管理
te sessions list --json --cwd .
te sessions show ses_abc123
te sessions fork ses_abc123 --upto 12
te sessions export ses_abc123 --out report.html
te sessions search "测试失败" --limit 20
te sessions delete ses_abc123

# 模型列表、余额、信任与调试
te models --base-url https://api.deepseek.com
te provider list
te provider set --name openai --kind openai --base-url https://api.openai.com/v1 --model gpt-4o --api-key "$OPENAI_API_KEY"
printf '%s\n' "$API_KEY" | te provider set --name anthropic --kind anthropic --base-url https://api.anthropic.com --model claude-sonnet-5-6 --api-key-stdin
te provider remove openai --json
te balance --provider deepseek
te trust status
te trust allow .
te debug app.py --break app.py:12 --eval "len(items)"

# 查看完整帮助
te --help
te run --help
```

### 6.6 配置文件与目录

- **Tea 主目录 `~/.tea`**：与 `~/.claude`、`~/.codex` 同级的用户目录（Windows `C:\Users\<用户名>\.tea`，Linux / macOS `$HOME/.tea`），可用 `TEA_CONFIG_DIR` 直接覆盖整个目录，或设置 `TEA_HOME` 使用 `$TEA_HOME/.tea`（测试 / 隔离用）。目录内容：
  - `tea_config.toml`：用户通用配置（provider、model、角色模型 planner / verifier / summarizer / subagent、`[[permissions]]`、`[[hooks]]`、`[subagent]`、`[verify]`、`[compaction]`（threshold_ratio / headroom_tokens / summary_max_tokens）、`[team]`（enabled / auto_nudge）、`[ptc]`（enabled / timeout_ms / max_subcalls / max_parallel / max_output_chars）、`[layout]`（mode / auto_clean_scratch；项目级规范在受信任工作区的 `.tea/layout.toml`：mode / language / scratch_dir / [dirs] / [allow] / [ignore]）等）；旧版 `config.toml` 读取时自动迁移到新文件名（保留旧文件）。
  - `[[hooks]]`（写在 `tea_config.toml` 中）：在 `pre_tool`、`post_tool`、`turn_end` 时运行一条命令，例如 `event = "pre_tool"`、`matcher = "shell"`、`command = "…"`。事件以一个 JSON 对象写入命令的标准输入，字段名与 Claude Code 的钩子相同（`hook_event_name`、`cwd`、`tool_name`、`tool_input`、`tool_use_id`），值是 Tea 的事件名与工具名（如 `pre_tool`、`shell`）；简短的命令也可以读 `TEA_TOOL_NAME`、`TEA_TOOL_ARGS` 等环境变量。从 Claude Code 导入的插件，其钩子收到的是 Claude Code 的事件名、工具名与参数名（如 `PreToolUse`、`Bash`、`file_path`），不用改写。`pre_tool` 钩子用退出码 2、`{"decision":"block","reason":"…"}` 或 Claude Code 的 `permissionDecision` 阻止调用。参数太长、放不进环境变量时不设 `TEA_TOOL_ARGS`，此时用到这个变量的 `pre_tool` 钩子会阻止调用，并提示改读标准输入。在 Windows 上，`cmd` 会当作命令处理的字符在 `TEA_TOOL_ARGS` 中写成 `\u0026` 这样的 JSON 转义，在其他变量中换成空格。
  - `mcp_config.toml`：MCP 服务器独立配置（顶层 `[[servers]]`，每条含 command/args/url/env/headers/pass_env/inherit_env/cwd/timeout_ms/allow_tools/oauth/enabled 等）；旧版 `config.toml` 里的 `[mcp]` / `[[mcp.servers]]` 会自动迁移；项目级为受信任工作区的 `.tea/mcp_config.toml`。
  - `ui_config.json`：桌面端设置（主题、语言、服务商 profile、新会话默认值、提示词、调试断点与监视表达式等）；旧版 `native-ui.json` 自动迁移。
  - `providers_config.json`（服务商档案；`api_key` 在 Windows 上用 DPAPI 加密并带 `dpapi:v1:` 前缀，Unix 以 0600 权限保存，旧明文条目在加载时立即原子重写为 `dpapi:v1:` 密文（Unix 保持明文 JSON，权限 0600））、`mcp-oauth-*.json`（MCP OAuth token 缓存，Windows 上同样用 `dpapi:v1:` 加密、Unix 0600）、`approvals_config.toml`（持久「总是允许」授权）、`sources_config.json`（已接入仓库注册表，按 `skills` / `plugins` 作用域分开存储）、`hidden_config.json`（从 Tea 隐藏的外部 skills/plugins 注册表）、`mcp-market-cache.json`（MCP 市场目录缓存，6 小时过期）、`audit_config.json`（第三方 skill/plugin/MCP 审计台账）、`cua_config.json`（Computer Use 开关、系统输入开关与按 exe 路径保存的授权）、`agent-sessions/`（外部 Agent 接管时的临时能力注入目录，退出即清理）等；旧版 `providers.json` / `approvals.toml` / `sources.json` / `hidden.json` 同样会在读取时迁移。
  - `skills/`、`plugins/`、`sources-meta/`（远程仓库的轻量元数据缓存，按作用域 / 仓库 id 存放，6 小时过期）、`native-drafts/`（编辑器草稿）等。`skills/` 是 Tea 全局技能目录，启动时自动创建；桌面端启动或刷新技能列表时，会把 `~/.claude/skills`、`~/.codex/skills`、`~/.agents/skills`、`~/.dsh/skills` 等外部目录中的技能复制到 `~/.tea/skills/` 统一管理（已有同名目录不覆盖，已从 Tea 移除的不会重新导入，外部源文件始终保留）。
  - `projects/<项目键>/project.json`：记录该键对应的规范化工作区绝对路径与键名；`projects/<项目键>/sessions/<会话 id>/events.jsonl`：该工作区的全部会话事件日志；`projects/<项目键>/sessions/registry.jsonl`（会话注册/删除 tombstone）、`projects/<项目键>/search-index/`（纯 Rust 会话搜索索引）、`projects/<项目键>/team/board.jsonl`（共享 Team 板）也在同一项目目录下。项目键由工作区文件夹名（清洗为小写字母、数字、`-`、`_`，最多 40 字符）与规范化路径（canonical、斜杠分隔、Windows 下小写）的 8 位十六进制稳定 FNV-1a 哈希组成，例如 `tea-a1b2c3d4`。
- **旧目录迁移**：首次使用 `~/.tea` 时，会把旧版配置目录（Windows `%APPDATA%\tea`，Linux / macOS `$XDG_CONFIG_HOME/tea` 或 `~/.config/tea`）中缺失的文件 / 子目录一次性复制到 `~/.tea`（不覆盖 `~/.tea` 已有文件，不删除旧目录；设置 `TEA_CONFIG_DIR` / `TEA_HOME` 时不迁移）。旧版会话 `<工作区>/.tea/sessions/<id>` 仍可列出、查看、搜索与 resume，并在首次访问时尽力迁移到 `~/.tea/projects/<项目键>/sessions/`（复制成功后清理旧目录；工作区只读或迁移失败时退回读取旧路径）。
- **工作区 `.tea`**（按项目保留，不随会话迁移）：`.tea/tea_config.toml`（通用配置，信任后生效）、`.tea/mcp_config.toml`（项目 MCP 配置）、`.tea/artifacts`、`.tea/exports`（`te sessions export` 默认输出目录）、`.tea/attachments`、`.tea/MEMORY.md`、`.tea/skills/`、`.tea/orchestrator.json`、`.tea/worktrees/`。
- **sidecar 查找顺序**（桌面端）：`TEA_BIN` → 桌面程序同目录下的 `te`（或 `te-<triple>`）→ 构建目录 `target/debug/te` 或 `target/release/te` → `PATH`。

### 6.7 多 Agent 控制（`te agents` 与桌面 Agents 视图）

Tea 的 `crates/tea-agents` 把 Claude Code、Codex、ACP 生态 Agent 与 Tea 会话收进一个控制面；桌面端左侧活动栏最后一个「Agents」图标打开舰队列表与详情（时间线、输入框、审批卡片、Guide to completion 自动指导、New agent 表单），不影响正在运行的 Chats。

- **Claude Code**：`te agents list` 通过 `claude agents --json --all` 发现运行中的交互/后台会话（并合并 `~/.claude/projects/**/*.jsonl` 历史）；`te agents spawn --provider claude --prompt …` 启动后台会话；`te agents send <key> …` 在空闲时 `stop` 后 `--bg --resume <session-id>` 继续同一会话，忙时排队（`--now` 中断并立即发送）。对正在运行的交互会话发送消息时由 Claude 自动派生副本（fork），原会话不被修改。
- **Codex**：通过 `codex app-server` JSON-RPC（`thread/start`、`thread/resume`、`thread/fork`、`turn/start`、`turn/steer`、`turn/interrupt` + 审批回执）控制；外部会话首次发送先 fork 成 Tea 管理的副本。真实 `~/.codex` 因过期 ChatGPT 凭据卡在 cloud-config 时自动改用 `~/.tea/codex-home`（仅复制 `config.toml`，不含 `auth.json`）。CLI 的 `spawn` / `send` 会等待回合完成后打印最终回答。
- **ACP Agent**：`te agents spawn --provider acp --agent gemini --prompt …`（目录中 23 个 ACP Agent：Gemini CLI、OpenCode、Goose、Cline、Cursor、Copilot、Kimi、Droid、Qwen Code、CodeBuddy、Grok 等）；`session/request_permission` 在桌面端显示为批准/拒绝卡片，CLI 等待时需显式 `--auto-approve` 才会自动批准。ACP 会话只在 Tea 进程存活期间存在，暂不支持中断。
- **Tea 会话**：只读镜像进同一列表/时间线；继续对话请在 Chats 中打开。
- **能力共享（MCP / Skills / Plugins / Hooks）**：Tea 启动或接管的外部 Agent（Claude Code / Codex / ACP）自动获得会话级能力注入：Tea 配置的 MCP 服务器、启用插件贡献的 MCP 服务器，以及 `tea_harness` 桥接（`tea-mcp-bridge` 通过只读 MCP 工具暴露 Tea 的 skills / rules / plugins / commands）。注入使用 `~/.tea/agent-sessions/<session>/` 临时目录，随会话停止 / 退出 / 崩溃自动清理；绝不写入 `~/.claude`、`~/.codex` 或项目 `.claude/.agents/.dsh`。Claude 使用一次性 `--mcp-config`、`--settings`（同步 hooks）与 `--plugin-dir`（临时 skills / 命令）；Codex 使用每线程 `config.mcp_servers` 覆盖；ACP 使用 `session/new` 的 `mcpServers`。对正在运行的外部 Claude / Codex 会话不强杀、不中断：接管时由上游复制 / fork 出带能力的副本，原会话继续运行（原生运行中会话无法热注入属于上游限制）。退出 Tea 或会话结束后能力立即失效，不会污染外部 Agent 的原生配置。
- **自动指导**：`te agents guide <key> --goal "…" [--stay]`（或桌面端 Guide to completion）：空闲时检查最后一条助手消息是否包含 `[TEA_DONE]`，否则发送下一步督促，最多 `--max-nudges` 次。
- **工作中指示**：Agent 运行中，时间线尾部显示紧凑的三点脉冲（亮度从左到右移动）与每 5 秒轮换的趣味状态短语（7 种语言各有 12 条，按 Agent / 会话错开）；Chats 的忙碌行使用同一指示并保留 `· 第 N 步`；流式回复只有推理、尚无正文时，助手气泡内（Reasoning 折叠标题下方）也显示三点。
- **目录与图标**：桌面 Settings → Agents 列出 51 个受支持 Agent（内嵌品牌图标、本机是否安装/找到配置、ACP 标记）；Settings → Models & API → Provider library 列出 59 个服务商（点击即打开预填的编辑器）。
- **文件**：`~/.tea/agents-state.json`（指令、Claude 后台短 id、Tea 管理的 Codex 线程）；`~/.tea/codex-home/`（隔离回退 home）；`~/.tea/agent-sessions/`（临时能力注入目录，自动清理）；`tea-mcp-bridge`（随安装包分发的只读 harness 能力桥接程序，`TEA_BRIDGE_BIN` 可覆盖路径）。
- **同文件并发隔离与合并**：在 git 仓库中 `te agents spawn` 默认给新 Agent 建独立 worktree（`.tea/worktrees/agents/<id>`，分支 `tea/agent-<id>`；`--no-isolate` 关闭），主工作区不被直接改；`te agents diff <key>` 看补丁、`te agents apply <key>` 直接应用到干净主工作区、`te agents cleanup <key> [--force]` 清理（未合并分支保留；有未提交文件，或有不在任何分支上的提交时拒绝，`--force` 强制清理）。打开的工作区是仓库子文件夹时，Agent 在 worktree 的同一子文件夹中工作。`te agents merge <key> [--check CMD]… [--no-commit]` 在临时 integration worktree 对 agent 分支做三方合并并运行检查（默认自动探测项目 build/test），全部通过且主工作区干净才以**真实 merge commit** 落入主分支（`--no-commit` 改为未暂存改动；无法探测项目或未传 `--check` 时默认拒绝空检查合并，需显式 `--no-detect`）。多个 `merge` 可以同时运行，会自动排队，每个都在前一个的结果上合并和检查；检查期间主分支有新提交时拒绝合并，重试即可。后合并的分支与已合并改动不重叠会自动合并两边改动；冲突时主工作区不变，用 `te agents sync <key>` 把 main 合入该 agent 的 worktree（冲突标记落在冲突文件里），解决并 `git add` 后再 `te agents merge <key>`；`te agents sync <key> --abort` 取消同步合并。`te agents merge --all` 依次合并当前仓库里所有已完成的 Agent：先列出顺序和被多个 Agent 改过的文件，再逐个合并并检查；检查失败只影响该 Agent。有冲突的留到最后，把 main 合入它的 worktree，并发消息请该 Agent 解决（会消耗它的 token；`--no-hand-back` 只报告，不动 worktree、不发消息），等它完成后再运行一次。仍在工作的 Agent 会跳过；有 Agent 未能合并时退出码为 1；不能与 `--no-commit` 同用。共享工作区中两个活跃 Agent 改同一文件默认只提示重叠、不暂停任何人（两边可继续完成各自功能）；设 `TEA_AGENT_CONFLICT_POLICY=pause` 可暂停/中断后写者，用 `te agents resume <key>` 确认后恢复。合并采用真正的三方 git merge（不同区域的同文件改动自动合并，冲突才报错且不改主工作区）。Tea 的写入工具（`write/edit/apply_patch/office/revert/memory`）和桌面编辑器使用 `<workspace>/.tea/locks/` 跨进程文件锁；shell 与外部 CLI 自身写入不在锁内。


<!-- lang:en -->
# Tea Help

Tea is a pure-Rust coding and office agent harness plus a native desktop IDE (`tea-native`, eframe / egui + OpenGL, no WebView, no JavaScript) shipped from the same repository. Open this page any time from `Help → Documentation`. It covers what Tea is, every keyboard shortcut, the key desktop settings, and how to use the `te` command line. Run `te --help` or `te <command> --help` for the full option list.

## 1. What is Tea

- **Agent harness (`te` CLI / sidecar)** — context engineering (layered system prompt, automatic / manual compaction, model-managed context), tool dispatch (file read/write, patches, shell, search, web_fetch, Office documents, subagents, …), permission approvals, a verify-on-stop gate, isolation (sandbox, taint protection) and an append-only event log.
- **Desktop app (`tea-native`)** — a native GUI that drives the `te rpc` sidecar over JSONL RPC: chat, file editor, global search, Source Control, Items / Tasks orchestration, Skills / Plugins / Memory, a separate debug window and an external terminal.
- **Providers** — DeepSeek (default; `deepseek-flash` / `deepseek-v4-pro`), Anthropic Messages API, any OpenAI-compatible endpoint; the CLI also has an offline `mock` provider (tests and demos only, not offered in the desktop app).
- **Sessions** — Tea's home is `~/.tea` in your user folder (same location as `~/.claude` and `~/.codex`; Windows `C:\Users\<name>\.tea`), holding configuration files and chat history. Each workspace's session events append to `~/.tea/projects/<project-key>/sessions/<session id>/events.jsonl` (project key = sanitized workspace folder name + 8-hex path hash, e.g. `tea-a1b2c3d4`); artifacts still go to workspace `.tea/artifacts`. Sessions can be resumed, forked, rewound, exported and deleted; legacy `<workspace>/.tea/sessions/` logs stay visible and are migrated automatically on first access.
- **Targets** — Rust / Python / C / C++ projects and docx / pptx / xlsx office documents.

## 2. Interface and workspaces

- **Workspace** — `File → Open workspace…` picks the project folder, or click the folder chip under the composer. Project-level `.tea/tea_config.toml` (and `.tea/mcp_config.toml` for MCP) only takes effect after the workspace is trusted (see "Workspace trust" in section 3).
- **Layout** — the left activity rail holds Skills / Plugins / Files / Source Control / Items / Memory / Chats with the settings gear at the bottom; clicking the speech-bubble Chats icon fills the whole sidebar with the chat-history manager (a full-width New chat action plus the session list, with Resume / Fork / Rewind / Copy session id / Delete via the row "…" button or right-click); other views no longer pin a mini chat-history pane at the bottom. The main column holds the chat or file tabs. The debugger is a separate window opened from `Run → Open debug window`.
- **Title-bar search** — the centered global search box. `Ctrl+P` searches files only, `Ctrl+Shift+O` symbols only, `Ctrl+Shift+F` file contents only; results refresh after a ~100 ms debounce, `↑ / ↓` select, `Enter` opens, `Esc` clears and closes.
- **Chat mode** — the "Chat" toggle at the bottom-left of the composer sends messages straight into the current session: streaming answers, tool cards, approval dialogs, Markdown rendering. Tool cards collapse/expand by clicking their header row (the chevron/icon next to the tool name); `read` previews render by file type (Markdown as formatted documents, Python/Rust/etc. as syntax-highlighted code, diffs with red/green lines). You can keep typing while a turn runs: messages queue and are sent when the turn ends (Send now / Clear on the queue bar). Paste (`Ctrl+V`) or drop images, up to 8 per message; images are supported in Chat mode only.
- **Task mode** — switch the composer to "Task" to dispatch the prompt to the orchestrator (Items / Tasks). Pick the owning Item under the composer (Inbox by default, or create one). Each task gets its own session, approvals and verification report; git repositories isolate tasks in worktrees automatically. Manage tasks from the Items view: pause, cancel, steer, diff, apply and cleanup. Diff and Apply include new files, binary files and the agent's commits. Cleanup is refused when there are uncommitted files or commits found in no other branch; the button then turns into Discard changes.
- **Items / Tasks** — an Item is a durable work theme (title, goal, brief, associated projects) grouping related tasks and delivered files; tasks run concurrently in the background (up to 3 by default in the desktop app). Only tasks dispatched on this computer start automatically; queued tasks that came with a cloned repository stay queued and say why. If the opened workspace is a subfolder of the repository, the task works in the same subfolder of its worktree.
- **Editor** — open files from the Files view as tabs (syntax highlighting, Office preview, breakpoint gutter). `Ctrl+S` saves; closing a dirty tab or the window asks first; manual edits are persisted atomically per workspace + path and restored when reopened.
- **Skills / Plugins / Memory** — Skills are on-demand instructions and workflows (`SKILL.md`); Plugins bundle skills, hooks and MCP servers (disabled after install until you enable them); the Plugins page has two primary tabs, "Agent plugins" and "IDE extensions": IDE extensions import/enable VS Code-compatible extensions (`.vsix` or a directory, stored separately under `<config dir>/extensions`, disabled by default; JS/TS runs in a lazily started separate Node/Bun child process — Node.js or Bun must be installed — with a built-in subset of the `vscode` API; clicking a row opens a detail tab in the main column); Memory shows and edits the workspace `.tea/MEMORY.md`. **Text selection**: dragging across chat or any UI text shows the floating action pill (Quote / Side question); **right-clicking the highlighted selection** opens a context menu with **Add to conversation** (quote it into the main composer), **Copy** (clipboard), and **Side question** (open the side panel pre-quoted). The security audit gate is itself an opt-in plugin (`tea-audit`, standalone Rust crate + prompt + skill hosted in this GitHub repository under `plugins/tea-audit/`, **not compiled into Tea**): **not installed or enabled by default** — open Settings → Plugins → Security audit plugin, click **Install audit plugin** (downloads the source and compiles the engine with local cargo), then **Enable audit** (risk: the plugin contains attack-command examples that antivirus software may falsely flag/delete — `Backdoor/Meterpreter.bd` on 2026-12-29 — and when enabled third-party artifact contents go to the configured model for review and failed audits block installs). Skill repositories and plugin repositories are managed **separately and independently**: open "Skill repositories" from the Skills panel (or Settings → Skills) to connect repositories that feed only the Skills catalog; open "Plugin repositories" from the Plugins panel (or Settings → Plugins) for repositories that feed only the Plugins catalog. The same repository URL can be connected once in each scope. Remote repositories connect by GitHub URL only (`https://github.com/owner/repo` or `owner/repo`) — **nothing is cloned and the full repository is never downloaded**: Tea browses lightweight metadata (listing and descriptions, cached under `~/.tea/sources-meta/`) lazily through the GitHub API, and downloads only the files of the skill or plugin you choose to install. Local folders are also supported and scanned in place. Every installed skill and plugin (including entries from Claude Code / Codex / DeepSeek directories or connected repositories) has a Remove button: Tea-owned copies are deleted from disk, while external entries are only hidden from Tea in `~/.tea/hidden_config.json` — source files under `~/.claude`, `~/.codex`, etc. are never deleted, and reinstalling makes them visible again.
- **Source Control / change review** — scopes `AI changes` (default) / Working / Staged / Branch. **AI changes** lists the files AI edited in this session (tool chip + path + Pending; works without git and includes new files); click to open a full-width **side-by-side** tab (Before | After, line numbers, `+N/-M`, tinted edits) with Confirm change (`change/accepted`) and Revert change. Revert goes back to the state before the AI's first change to that file in the session (new files are deleted); several edits of one file show as one change. Files that a command has changed are listed too; they can be confirmed but not reverted. Revert asks first if the file also holds changes the AI did not make or the editor has unsaved text; the replaced version is kept in `.tea/artifacts/`.
- **Dockable chat** — drag the 20px grip at the far left of the chat top bar (or right-click for the dock menu) to dock the chat in the main column (default), the sidebar (vertical split with a draggable seam, double-click resets) or a floating, movable, resizable window; stored in `ui_config.json`.
- **Local CLI subscriptions** — Settings → Models & API → Local CLI subscriptions detects the local Claude Code / Codex CLIs (version and login state; presence only, tokens are never read). "New session with …" opens the Agents New-agent form prefilled with that provider, reusing the user subscription without an API key.
- **Command palette** — `Ctrl+Shift+P` (type to filter, ↑/↓, Enter, Esc): go to the 9 views, open settings pages / dialogs, new chat, toggle sidebar, cycle theme, debug window, external terminal, compact context, chat dock; the context popover also shows a session **usage ring** (input / cache read / cache write / output and cache hit rate).
- **Terminal** — `Run → Open external terminal` (Ctrl + backtick key, or `Alt+F12`) opens the workspace folder in the system terminal; Tea has no embedded terminal.
- **MCP services** — manage MCP servers under Settings → MCP services: add / edit / delete / enable-disable manually and test connections (tool list); trusted-project and enabled-plugin MCP servers are listed read-only; the Marketplace tab browses the Claude Code / Codex / DeepSeek ecosystems and installs with one click (lightweight metadata fetched lazily and cached, no full repository clone; required environment variables are entered in password fields). Configuration lives in its own `~/.tea/mcp_config.toml` (top-level `[[servers]]`).
- **Debug (DAP)** — the separate debug window takes Program / Args / Adapter (auto-detected when empty: Python → debugpy, Rust / C / C++ → lldb-dap) and stop-on-entry; it supports breakpoints (condition, hit count, log message), stepping, call stack, Locals, Evaluate and Watch expressions.
- **Approvals** — tool calls that need confirmation open an approval card (tool, action, resource, reason, preview, a **risk badge** low / medium / high / critical, and a unified **diff preview** for write / edit / apply_patch): Deny, Deny with feedback, Allow once, Allow for session, Always allow. The gate is blocking and fail-closed; persisted grants and taint state are managed under Settings → Workspace trust.
- **How long a grant lasts** — commands that touch secrets or paths outside the workspace, or that are put together at run time, can only be allowed once. Commands that run code from the repository (`cargo test`, `npm test`, `pytest`, `make`, `go test`, `node x.js`, …) can be allowed for the session at most, because later the same command may run different code; Always allow is disabled for them.
- **Files with credentials** — `rg`, `grep -r` and similar commands ask first when files such as `.env` or a private key are in the searched folder. The built-in `grep` tool skips those files and names them at the end of its result; pass one as `path` to request access.
- **Text encodings** — Tea creates files in UTF-8. Existing files in GBK, GB18030, UTF-16 (with or without a byte order mark), UTF-32, Big5, Shift_JIS, EBCDIC and the like are recognised: they can be read, searched and edited, and they keep their encoding when saved. So are `AGENTS.md`, `CLAUDE.md`, `SKILL.md` and `.tea/MEMORY.md`. New text with a character that the encoding lacks is refused, not silently replaced. A file of only a few characters may be taken for the wrong encoding: if its text is garbled, tell Tea which encoding it has (“this file is Big5”), and Tea remembers it for the session. To convert a file to UTF-8, or to create one in another encoding (such as a GBK `.bat`), just ask. EBCDIC has many code pages that differ in a few signs, and a file does not say which one it has: Tea guesses and says so, and if signs such as `[ ] ^ !` look wrong, tell it the code page (“IBM037”). DOS code pages (such as `cp437`), national EBCDIC, Johab, EUC-TW, HZ, ISO-2022-KR and UTF-7 are supported too, but not recognised, so they have to be named. ISO-2022-CN, Shift_JIS-2004, EUC-JIS-2004 and T.61 are not supported, and of EUC-TW only the first plane, which has the common characters. Files that were not searched, because their encoding is unknown or they are larger than 4 MB, are listed at the end of the search result.
- **Session actions** — open the Chats view from the activity rail's speech-bubble icon; use the full-width New chat action to start a new conversation (the current one keeps running in the background), click a session row to switch/resume it, and use the row "…" button or right-click to Resume / Fork / Rewind / Copy session id / Delete.

## 3. Permission modes, reasoning effort and step timeout

### Permission modes

The shield chip at the bottom of the composer shows the live mode; click it to switch, or press `Shift+Tab` while the composer is focused to cycle: Read only → Smart authorization → Full access → Read only. Changes apply to the running session immediately and persist.

| Mode | Label | Behaviour |
| --- | --- | --- |
| `read-only` | Read only | Reads files only; edits and commands are blocked or need approval |
| `workspace-write` | Smart authorization (default) | Runs lower-risk actions; asks before risky ones |
| `full-access` | Full access | Edits files and runs commands without asking |

- The default is `workspace-write` on both desktop and CLI: `te run` / `te tui` / `te rpc` / `te task` default `--policy-mode` to `workspace-write`; full access requires an explicit `--policy-mode full-access` (pass it explicitly in headless automation / evals that need it).
- `[[permissions]]` rules (allow / ask / deny) in `.tea/tea_config.toml` apply together with workspace trust.
- **Workspace trust** — trust the workspace in Settings → Workspace trust (or `File → Workspace trust & configuration…`), or run `te trust allow`. Project config is not loaded until then. The same page lists the session safety area (taint source and clearing) and persisted approvals. The language server for Rust projects (rust-analyzer) also starts only in a trusted workspace, because `rust-toolchain.toml`, `.cargo/config.toml` and `rust-project.json` can choose the programs it runs; Tea asks before it changes one of these files. Once started it does not run `build.rs`, procedural macros or `cargo check`: `verify`, which needs an approval, does that.
- **What an approval covers** — an approval for `web_fetch` is remembered per site (scheme, host and port); a page that redirects to another site is not followed, the model has to request the new address. An approval for `plugin_market` covers searching and browsing only: every install, enable or remove asks. A `[[permissions]]` rule written by hand can still allow a whole tool at once (`action = "tool.web_fetch"`, `resource = "*"`).
- **Untrusted content (taint)** — web pages and MCP results, and files, search results, command output or subagent answers that seem to contain instructions, taint the session. From then on, calls that write files, run commands, install plugins or operate the computer are confirmed one by one (except with full access).

### Reasoning effort

Set it in the model popover (the model chip under the composer) or under Settings → Agent & session; changes are sent live to the sidecar for following turns (a running turn keeps the setting it started with).

- Choices: `default` (empty, provider default), `off` (`none` is an alias), and the tiers `minimal` / `low` / `medium` / `high` / `xhigh` / `max` / `ultra` / `ultrahigh`.
- The tier list comes from per-model metadata in the local Codex model catalog (`commandcode-models.json` / `models_cache.json` / `models.json`, or `model_catalog_json` in the Codex `config.toml`) when available; unknown models fall back to the built-in list above, and a saved tier missing from the list is appended so it stays visible.
- Labels are always the lowercase English tier names (`default`, `low`, `high`, `max`, …), matching the values sent to providers.
- Anthropic endpoints: Claude 4.6 and later get `output_config.effort`, earlier models `thinking.budget_tokens`. Models that always think (such as Claude 5.6) take `off` as `low`. OpenAI-compatible endpoints forward `reasoning_effort` as-is.

### Step timeout and other session settings

- **Step timeout** — Settings → Agent & session → Step timeout, in seconds, **default 300**, `0` = no limit, clamped to 3600. Type exact seconds in the plain text box (the number cannot be dragged); a labeled track below (No limit / 30s / 1m / 2m / 5m / 10m / 30m / 1h) can be dragged or clicked to adjust it. A tool step that runs longer is interrupted and a timeout observation with partial output is returned to the model, which decides whether to keep waiting, read more output or skip. A write that was reported as timed out never reaches the disk afterwards; one that had already begun is finished and reports its real result. Changes take effect on the next turn. CLI equivalent: `--step-timeout` (also 300 unless you pass it).
- **Plan before acting (plan_first) / Verify on stop (verify_gate)** — plan first is **off by default** (set `plan_first = true` in `tea_config.toml` or enable the desktop checkbox; when enabled the planner emits a Done checklist first and simple follow-ups skip it). Verify is on by default: after file changes run the detected build / test verify plan automatically and feed failures back to the model. Source changes made by commands (including `git mv` and commands picked for `verify`), background jobs and MCP tools need verification too; only the project's own checks decide whether the turn is verified. An identical call, while nothing changes, gets a reminder from the 3rd time and is blocked from the 5th.
- **Context window** — optional token override of the model's context window; enables evidence-preserving compaction. The default is 1,000,000 for Claude 4.6 and later and 200,000 for earlier ones; with a smaller value, Tea compacts earlier and each request costs less. The context popover in the composer offers Compact now at any time: immediately when idle, at turn end while running. Stop cancels a compaction that is under way. A session has one checkpoint that is updated on each compaction, and the request being worked on is kept word for word. If the provider refuses a request as too long, Tea compacts and retries (at most 3 times).

### PTC mode (Programmatic Tool Calling)

- **Enabling** — desktop Settings → Agent & session → **PTC mode** checkbox (applies to new sessions; when connected it also sends `set_ptc_mode` live for subsequent turns), CLI `--ptc` (`te run / te rpc / te tui / te task dispatch|steer`), or `[ptc] enabled = true` in `tea_config.toml`; `te rpc` also accepts `set_ptc_mode {enabled}` and reports `ptc_mode` in `get_state`.
- **What the model sees** — only `run_code` as a direct tool plus a generated TypeScript SDK in the system prompt (`tools.read: (args: {...}) => Promise<string>`, …; sorted by name, deterministic, no workspace paths — cache-friendly). Direct calls to any other tool name are rejected in PTC mode with a hint to use `tools.<name>(args)`.
- **Writing a program** — `run_code` takes two required arguments: `code` (the body of an async function; top-level `await` / `return` work; JavaScript or erasable-syntax TypeScript — annotations, interfaces, type aliases, generics, `as`, `satisfies`, `!` are stripped; no `import/export`) and `description` (the call label). Inside the program call `await tools.<name>(args)`: a successful call resolves to the tool's text result; a failed or denied call rejects with `ToolCallError` (`toolName`, `message`) that `try/catch` can handle. Only values passed to `inspect(...)` / `console.log(...)` and the `return` value come back to the model context; intermediate results stay inside the program. `Promise.all` overlaps parallel-safe read-only calls (bounded by `max_parallel`); mutating calls run one at a time in submission order.
- **Permissions & safety** — executes in a pure-Rust embedded engine (Boa 0.22 + oxc 0.164) with no Node / Python dependency; the program itself has no file, network or subprocess capability — every side effect goes through `tools.*` back into the kernel and the same policy / approval / hooks / taint pipeline as native tools (sub-call ids `<parent>:ptc:<n>`; `policy/decision`, `approval/*` and `hooks` events fire normally; `ptc/started`, `ptc/dispatch_start`, `ptc/dispatch`, `ptc/finished` are recorded — visible in CLI `--json`, the desktop Events panel and exported HTML, with a timeline notice for failed sub-calls in the desktop UI). Reading injected or external content in a sub-call raises taint (persisted across turns): later side-effect sub-calls are escalated to one-time approval; program output containing untrusted content is wrapped in the `<<<EXTERNAL_CONTENT>>>` envelope; files mutated by sub-calls are aggregated into `run_code.changed_paths` (`file/changed`, scope audit, LSP diagnostics and the verify gate apply as usual); `computer` screenshots are attached to the `run_code` result.
- **Limits (defaults)** — 120 s per program (including tool calls and approval waits), 200 tool calls, 8 parallel sub-calls, 24 000 output characters. Tunable via `[ptc]`: `enabled`, `timeout_ms` (1 000–600 000), `max_subcalls` (1–10 000), `max_parallel` (1–64), `max_output_chars` (256–1 000 000). Sub-agents keep using native tool mode.

### Workspace layout & naming convention (Layout convention)

- **What it does (`enforce` by default)**: new files of the model go to the right place and get names that say what they hold. Before writing, the kernel compares the path with **the folders and names the project already has**. A bad one is rejected with a path that can be used as it is: ``[layout] blocked: … Suggested path: `src/helper.rs`.`` There is no fixed allow-list, and ordinary names pass. Existing files are never checked, renamed or deleted.
- **Place** (a folder with a manifest such as `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod` or `pom.xml` is a project; a subfolder with its own manifest is checked as a package of its own):
  - Source code goes in the source folder (`src/`, `lib/`, `app/` or the Python package); tests, documents, scripts, data and images go in theirs. If the project has `doc/` or `spec/`, that one is used; the defaults `docs/`, `tests/` and so on only apply when there is none.
  - The top level is for entry points, configuration and well-known documents (`README`, `CHANGELOG`, `AGENTS.md`, …). A small project that keeps its code at the top level may go on doing so.
  - No second folder for one purpose: no `test/` next to `tests/`, no `helpers/` next to `utils/`.
- **Names**:
  - names that say nothing: `untitled.rs`, `foo.ts`, `a.py`, `test1.py`, `utils2.ts`, `新建文本文档.txt`;
  - a copy instead of a change: `parser_new.rs`, `parser2.rs` or `parser copy.rs` next to `parser.rs`;
  - temporary files (`*.tmp`, `*.bak`, `*.log`, and `debug_*.py`, `output.txt` and the like at the top level) belong in `.tea/scratch/`;
  - another style than the files around it (`user-menu.tsx` among `UserCard.tsx` and the like), names the language cannot use (`order-items/`, which Python cannot import, or `LoaderTest.py`, which pytest does not find) and names Windows cannot store (`aux.rs`). Names in Chinese and other scripts are fine.
- **Exceptions**: a file that you name in a message passes (if you only give its name, the folder still has to fit). After a rejection, the same call passes when the model sends it again, and the result says so, because some tools need a particular path; with a `.tea/layout.toml` the rules are final. In a folder without a manifest only names are checked. Names are free in folders such as `examples/`, `fixtures/` and `data/`; folders that start with a dot and generated ones such as `target/` and `node_modules/` are not checked.
- **`.tea/layout.toml`** (project-level, trusted): `mode = "enforce" | "fix" | "warn" | "off"`, `language = "auto" | "rust" | "python" | "typescript" | "go" | "c" | "cpp" | "generic"`, `scratch_dir = ".tea/scratch"`, `[dirs]` (override `src/tests/docs/scripts/examples/benches/fixtures/assets/config/data`), `[allow] root_files/root_dirs`, `[ignore] paths = ["vendor/**", "*.snap"]`. User defaults live in `~/.tea/tea_config.toml` under `[layout]` (`mode`, `auto_clean_scratch`). A file with a mistake, or in a workspace that is not trusted, is not used at all; `te` warns about it when it starts, the desktop app lists it in Settings → Workspace trust, and a rejection says why (such as the line with the mistake).
- **Modes**: `enforce` (default — reject with `Suggested path`; switchable via `--layout-mode`, RPC `set_layout_mode`, desktop Settings), `fix` (automatically write to the convention path, result notes `[layout] wrote … (moved from …)`, event `layout/fixed`), `warn` (do not block; result gets a `[layout] note …`, event `layout/violation`), `off` (no checks, no prompt section). Changes apply to subsequent turns.
- **Files that commands create**: `shell`, `verify`, `run_code` and MCP tools can write files directly, so new files are checked after they finish. Bad ones are listed in the tool result (`[layout] note: a command created files …`, event `layout/suspicious`); **nothing is deleted**.
- **Agent-files ledger**: files created by the model through tools (or `fix` relocation) are recorded in `.tea/agent-files.jsonl` (path/tool/call_id/session/kind/sha256); the desktop file tree shows a primary-colour dot for agent-created files (tooltip “Created by agent”) and the AI-changes list tags new files as `new file`; `te layout clean` removes only agent-created files whose content still matches the recorded SHA-256 (dry-run by default, `--yes` to apply) plus `.tea/scratch/`; **your own files are never touched**.
- **CLI**: `te layout show [--json]` (effective mode, folders, allow and ignore lists + prompt-section preview), `te layout check [--json]` (read-only: checks every existing file as if it were new and suggests paths; exit code 1 when findings exist), `te layout clean [--scratch] [--agent-files] [--yes] [--json]`.
- **Desktop**: Settings → Agent & session (and the New session settings dialog) → **Layout** card: `Follow config (default) / Enforce / Warn / Fix automatically / Off` (persisted; when connected, `set_layout_mode` applies live to subsequent turns).

## 4. Settings hub

Open with `Ctrl+,` / `Ctrl+Alt+S` or `File → Settings…`. Settings is an independent fixed-size top-level window next to the main window: drag its header to move it anywhere on the desktop, but it cannot be resized by dragging edges or maximized; click the main or settings window to bring that window to front. `Esc` or Back closes it. The left navigation is grouped like a preferences sidebar:

- **General**
  - **Appearance & language** — four themes (Light / Cream / Green / Black) and seven UI languages (简体中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch).
  - **Models & API** — one-click provider presets: **DeepSeek** (`https://api.deepseek.com`, default model `deepseek-flash`, also `deepseek-v4-pro`), **Anthropic (Claude)**, **OpenAI**, **OpenRouter**, **Command Code**, plus **Custom provider** (full editor: wire format, base URL, auth style, default model, model list). Entering an API key creates or updates the profile; keys are masked (stored DPAPI-encrypted on Windows with the `dpapi:v1:` prefix, 0600 on Unix; legacy plaintext entries are atomically rewritten to `dpapi:v1:` on load — Unix keeps plaintext JSON with 0600 permissions; `encrypt_secrets = false` in `tea_config.toml` or `TEA_SECRETS=plaintext` opts out with a one-time warning and stores plaintext at the user's risk; DPAPI protects files at rest only and cannot defend against malware running as the same user); models can be fetched from the endpoint. Public endpoints must be HTTPS; plain HTTP is allowed only for loopback / private addresses.
  - **Agent & session** — policy (permission mode), Plan / Verify toggles, reasoning effort, step timeout, context window, provider/model and session defaults.
  - **Prompts** — saved reusable prompt templates; click one to insert it into the composer.
- **Tools**
  - **Skills** — installed list, bundled catalog, skill repositories (the page's Skill repositories entry manages only the skills scope) and details.
  - **Plugins** — installed plugins, bundled catalog, plugin repositories (the page's Plugin repositories entry manages only the plugins scope) and details. The top **Security audit plugin (tea-audit)** card is the explicit opt-in for the audit gate (the audit engine is not compiled into Tea; not installed or enabled by default): **Install audit plugin** downloads the `plugins/tea-audit/` source from the Tea GitHub repository and compiles the standalone engine `bin/tea-audit-plugin[.exe]` locally with cargo (Rust toolchain required; installed disabled); **Enable audit / Disable audit** toggles the gate; **Remove audit plugin** removes it; a source-only install without an engine shows a **Build audit plugin** button. The card always shows the enabling risk: the audit prompt/skill contain realistic attack-command examples (antivirus software may falsely flag/delete them — `Backdoor/Meterpreter.bd` on 2026-12-29); when enabled, third-party artifact contents are sent to the configured model for review and failed audits block installs until you trust that version.
  - **MCP services** — installed MCP servers (user / trusted project / enabled plugins) with add/edit/delete/enable/disable, connection tests (tool list), plus the Claude Code / Codex / DeepSeek MCP marketplaces.
  - **Agents** — locally detected coding agents, details and ACP readiness.
- **Data**
  - **Usage & runtime** — provider balance/usage and current session runtime state.
  - **Workspace trust** — trust status and effective config, plus the session safety area (taint source and clearing, persisted grants list and revocation).
  - **Agent Trace** — every Tea model call (main / planner / verifier / compaction / subagent / side question / other) is recorded in the session directory's `trace.jsonl` (on by default, full fidelity, no size cap; deleted together with the session; set `TEA_TRACE=0` to disable Tea's own trace). A loopback capture proxy (on by default, controlled by the toggle on this page) also routes Claude Code and Codex launched by Tea through `127.0.0.1:<port>` and records their requests/responses (capture files `<config dir>/agent-trace/captured-<route>.jsonl` persist until manually removed and are not deleted with sessions). The page has the capture-proxy toggle, its status (port / route URLs / error) and **Open Agent Trace window**, which opens a separate Agent Trace window (not the debug window) to filter sessions by source (Tea sessions / Claude Code / Codex / captured), search by role and keyword, and inspect each record in full (user input, the actual request's system prompt / message list / tool definitions / params, thinking + signature, answer, tool calls, tool results, finish reason, usage) — read-only and copyable.
- **Tea**
  - **About Tea** — app version, platform, configuration directory `~/.tea` (`Config dir`) and the sidecar binary path.

> The desktop app has no offline mock provider: on first run without a usable provider it asks you to configure a preset or custom provider; you can also set `DEEPSEEK_API_KEY` (or `ANTHROPIC_API_KEY` / `TEA_API_KEY`) in the environment beforehand.

## 5. Keyboard shortcuts

Everything Tea currently implements — identical to `ui::handle_shortcuts` and the menu labels. On macOS `Ctrl` is shown as `⌘` in menus; `Ctrl+Tab` / `Ctrl+Shift+Tab` are the exception: they also accept the physical `Ctrl` key on macOS (`⌘+Tab` belongs to the OS app switcher).

| Shortcut | Action |
| --- | --- |
| `Ctrl+P` | Go to file (title-bar search, files scope) |
| `Ctrl+Shift+O` | Go to symbol |
| `Ctrl+Shift+F` | Find in files (content search; same as Edit → Find in Files) |
| `Ctrl+Shift+P` | Open the command palette |
| `Ctrl+Shift+M` | Open / close the Problems dialog |
| `Ctrl+Shift+E` / `Alt+1` | Open the Files view |
| `Ctrl+B` | Toggle the sidebar |
| `Ctrl+N` | New chat |
| `Ctrl+W` | Close the active tab (never closes the chat tab) |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab (wraps; physical Ctrl on macOS) |
| `Ctrl+S` | Save the active file |
| `Ctrl+backtick` / `Alt+F12` | Open the workspace in the external terminal |
| `Ctrl+,` / `Ctrl+Alt+S` | Open / close Settings (toggle) |
| `Ctrl+Shift+B` / `Ctrl+F9` | Compile (Run → Compile) |
| `Shift+F10` | Run the project (Run → Run) |
| `F5` / `F9` | Start / continue debugging |
| `Shift+F5` / `Ctrl+F2` | Stop debugging |
| `F10` / `F8` | Step over |
| `F11` / `F7` | Step into |
| `Shift+F11` / `Shift+F8` | Step out |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo |
| `Ctrl+X` / `Ctrl+C` / `Ctrl+V` / `Ctrl+A` | Cut / copy / paste / select all |
| `Enter` | Send the message (composer) |
| `Shift+Enter` | Newline in the composer |
| `↑` / `↓` | Recall prompt history (↑ starts from single-line input; up to 200 entries) |
| `Shift+Tab` | Cycle the permission mode while the composer is focused: Read only → Smart authorization → Full access → Read only |
| `Esc` | Close a popup / floating window / dialog; stop the running turn; or send the next queued message immediately |
| `↑` / `↓` / `Enter` / `Esc` | Inside the title-bar search box: select / open / clear and close |

The external-terminal shortcut is Ctrl + ` (backtick key), alias Alt+F12.

Notes:

- While a blocking modal is open (approval card, unsaved-close confirmation) every global shortcut is suspended except `Esc`.
- `Esc` walks a priority chain: cancel the unsaved-close confirmation → Task diff / Steer / provider editor / Item / Fork-Rewind / prompt editor → skill or plugin details → title-bar menu → small dialogs (Problems, Events & output, New session settings, Trust, Host) → Documentation / Settings windows → composer popovers. If nothing is open it stops the running turn, otherwise it sends the next queued message immediately. While the search box has focus `Esc` belongs to the search box (clear and close the dropdown) and is not consumed by the global shortcuts.
- **Not bound**: Tea does not have in-file find / replace, go-to-line, command palette, multi-cursor, toggle comment, quick fix, rename, completion, delete line or `Ctrl+K` chords, so `Ctrl+F`, `Ctrl+H`, `Ctrl+G`, `Ctrl+Shift+P`, `Ctrl+Shift+A`, `Ctrl+D`, `Ctrl+/`, `Alt+Enter`, `Shift+F6`, `F2`, `Ctrl+Space`, `Ctrl+Shift+K` and `Ctrl+K` are deliberately **unbound** and keep their native meaning. `Run → Test`, `Open debug window`, `Events & output…` and the Help menu entries have no shortcuts either.
- Modifiers must match exactly: `Ctrl+B` never triggers `Ctrl+Shift+B`, `F5` never triggers `Shift+F5`, `F10` never triggers `Shift+F10`, `Ctrl+Tab` never triggers `Ctrl+Shift+Tab` (and vice versa).

## 6. CLI (te)

`te` is the harness command-line entry point; the desktop app itself drives a `te rpc` sidecar. Every subcommand supports `te <command> --help` for the full option list, and `te --help` lists all subcommands.

### 6.1 Providers and API keys

`--provider` accepts `mock`, `deepseek`, `openai-compatible` (alias `openai`), `anthropic` (alias `claude`). Without `--provider` and without a configured provider, the CLI falls back to `mock` (offline, no key needed).

| Environment variable | Meaning |
| --- | --- |
| `TEA_API_KEY` | Generic API key (highest priority) |
| `DEEPSEEK_API_KEY` / `OPENAI_API_KEY` | Keys for DeepSeek / OpenAI-compatible endpoints |
| `ANTHROPIC_API_KEY` | Key for the Anthropic Messages API |
| `TEA_BASE_URL` | OpenAI-compatible / DeepSeek endpoint (default `https://api.deepseek.com`) |
| `TEA_ANTHROPIC_BASE_URL` | Anthropic endpoint (default `https://api.anthropic.com`) |
| `TEA_ANTHROPIC_AUTH` | Set to `bearer` to use `Authorization: Bearer` for Anthropic endpoints |
| `TEA_MODEL` | Default model when `--model` is not passed |
| `TEA_CONFIG_DIR` | Tea home directory (config + session logs), default `~/.tea` (legacy `%APPDATA%\tea` or `~/.config/tea` missing entries are migrated on first use); when set, `~/.tea` is not read or written |
| `TEA_HOME` | Custom user home directory whose `.tea` subfolder is used (`$TEA_HOME/.tea`, for tests / isolation); disables legacy migration |
| `TEA_BIN` | Explicit path the desktop app uses to find the `te` sidecar |
| `TEA_TUI_PLAIN` | When set, forces `te tui` to use the line-oriented fallback |
| `TEA_DAP_ADAPTER` | Debug adapter command (overrides extension-based detection) |
| `TEA_LSP_CMD` | Overrides the LSP diagnostics command |
| `TEA_SANDBOX` | Limits where commands may write. When unset: Linux uses `bubblewrap`, or Landlock without it (Linux 5.19 or later); macOS uses Seatbelt; Windows does not limit them. Can be `bwrap`, `landlock`, `seatbelt`, `lowbox` (the Windows low-integrity write sandbox) or `none` (no limit). Writable are the workspace (the whole repository when it is in one), the temporary folders and `CARGO_TARGET_DIR`. `te doctor` shows the current state |
| `TEA_WEB_FETCH_ALLOW_PRIVATE` | Set to `1` to let `web_fetch` reach private / loopback hosts |
| `TEA_CLAUDE_BIN` / `TEA_CODEX_BIN` | Explicit Claude Code / Codex CLI executable paths (default: resolved on PATH) |
| `TEA_ACP_BIN_<AGENT_ID>` | Executable override for one ACP catalog agent (e.g. `TEA_ACP_BIN_GEMINI`) |

Default models: DeepSeek `deepseek-flash`, Anthropic `claude-sonnet-5-6`, mock `mock`.

### 6.2 Subcommands

| Command | Purpose |
| --- | --- |
| `te run --task <TEXT>` | Run one task headless; `--json` prints NDJSON events; exit code 0 when finished, 1 for other outcomes, 2 on errors |
| `te rpc` | JSONL RPC server on stdin / stdout (the entry point for the desktop app and IDE integrations) |
| `te tui` | Interactive terminal session (full-screen TUI; line-oriented fallback when not a TTY or when `TEA_TUI_PLAIN` is set) |
| `te sessions list / show / fork / rewind / export / search / delete / gc` | Inspect, branch, rewind, export (single-file offline HTML), full-text search (pure-Rust index), registered delete and tombstone collection |
| `te team status / board / members / tasks / task … / message / inbox / member-read / setup / mcp` | Shared Agent Team board (tasks, member status, messages; `--json`, `--as-member`; `setup` prints an MCP snippet for any client) |
| `te audit status / list / revoke / trust / rescan / scan` | Audit ledger and gate for third-party skills/plugins/MCP (`rescan` re-audits, `trust` records trust, `scan` runs deterministic checks only); `status` reports the opt-in `tea-audit` plugin state (`not-installed` / `disabled` / `enabled`) — the automatic gates run only while that plugin is installed and enabled |
| `te cua apps / windows / screenshot / tree / click / type / key / scroll / drag / move / show / activate / launch` | Direct desktop control (on the `tea-cua` backend, for UI testing/automation): window enumeration, PNG screenshots, UIA tree, keyboard/mouse input; window messages by default, `--system` for real SendInput (needed for egui/winit windows). A screenshot shows the content of the window without its title bar and borders, and that of a large window is scaled down; give positions as they are in the screenshot, and Tea converts them to the window |
| `te layout show [--json]` / `check [--json]` / `clean [--scratch] [--agent-files] [--yes] [--json]` | Layout & naming convention: `show` prints the effective mode, folders, allow and ignore lists and the prompt section; `check` is read-only and checks every existing file as if it were new (suggested paths; exit 1 on findings); `clean` removes `.tea/scratch` and unchanged agent-created files (dry-run by default) |
| `te doctor` | Environment probe: version, config dir, trust, permission rules, verify plan, LSP, toolchain, API keys, sandbox, MCP, hooks |
| `te models --base-url <URL>` | List models an endpoint exposes (`--kind openai` is OpenAI-compatible, the default; `--kind anthropic` is Anthropic) |
| `te provider list / set / remove` | Manage provider profiles (`list [--json]` shows only masked `key_hint` and `key_protected`, never the raw key; `set --name <NAME> [--api-key <KEY>\|-] [--api-key-stdin] [--id <ID>] [--kind openai\|anthropic] [--base-url <URL>] [--auth x-api-key\|bearer] [--model <MODEL>] [--json]`, key resolution: `--api-key` → `--api-key-stdin` → `TEA_API_KEY` → first line of non-terminal stdin; an existing profile (same `--id` or name) keeps its stored key when none is supplied; `remove <ID_OR_NAME> [--json]`); DPAPI-protected on Windows (`dpapi:v1:`) and 0600 on Unix by default; `encrypt_secrets = false` or `TEA_SECRETS=plaintext` opts into plaintext storage (one-time stderr warning, at the user's risk) |
| `te balance` | Query the provider account balance (DeepSeek) |
| `te trust status / allow [PATH] / revoke [PATH]` | Inspect, trust or revoke trust for a workspace |
| `te approvals list / revoke <INDEX> / clear` | Inspect, revoke or clear persisted "always allow" grants |
| `te taint status / clear` | Inspect or clear a session's taint flag (defaults to the most recently updated session) |
| `te search files / content / symbols <QUERY>` | Fast file, content (`--regex`, `--case-sensitive`) and symbol search |
| `te skills list / search / install / remove` | Manage skills (`install` accepts `--name` / `--path` / `--url`) |
| `te plugins list / search / install / remove / enable / disable` | Manage plugins |
| `te plugin add / list / remove / marketplace add\|list\|upgrade\|remove` | Codex-compatible plugin CLI (Claude spellings `install / uninstall / update` are accepted too): `marketplace add <owner/repo\|url\|local-dir> [--ref R]` connects Claude (`.claude-plugin/marketplace.json`) or Codex (`.agents/plugins/marketplace.json`) marketplaces; shared with the TUI/REPL `/plugin` slash command (alias `/plugins`) |
| `te ext list / search / candidates / install / import / remove / enable / disable / info / activate / run / runtime` | Manage VS Code-compatible IDE extensions (stored separately from agent plugins under `<config dir>/extensions`, disabled after install; `install <dir\|.vsix> [--enable]`, `import <id>` imports an extension from local VS Code directories, `run <command> [args…]` executes a command in the lazy Node/Bun extension host; global `--cwd` (alias `--workspace`), `--json`) |
| `te sources list / add <TARGET…> / remove / refresh / catalog` | Manage skill repositories (`--scope skills`) and plugin repositories (`--scope plugins`); `add` stores a GitHub URL or scans a local folder in place (no clone, no full-repo download) and downloads only the selected entry on install; several targets can be added at once |
| `te item list / show / create / update / delete` | Manage orchestration Items |
| `te task list / show / dispatch / cancel / pause / steer / cleanup / diff / apply` | Manage orchestration Tasks (`cancel` / `pause` work for running tasks too) |
| `te mcp list` | List the tools exposed by configured, enabled MCP servers (`--json`) |
| `te mcp servers / add / update / remove / enable / disable / test` | Manage MCP servers in `mcp_config.toml` (CRUD, enable/disable, per-server connection test; `servers --json` returns metadata without secrets) |
| `te debug <PROGRAM>` | One-shot DAP debugging (debugpy / lldb-dap) |
| `te ab` | Real-model / weak-model A/B benchmark |
| `te bus list / status / transcript / tasks / send / inbox / handoff` | Agent interop bus (`tea-bus`): list every agent status / current operation / progress / tasks / transcript, send messages, read the inbox and create handoff packages (`--json`) |

Most commands accept `--cwd <DIR>` (default: current directory; for `sessions`, `trust`, `approvals`, `taint`, `mcp`, `item`, `task` it is a global option), and most reporting commands accept `--json`.

### 6.3 Running tasks, RPC and TUI

`te run` options: `--provider`, `--model`, `--base-url`, `--task <TEXT>` (required), `--json`, `--events <FILE>` (event log path; default `~/.tea/projects/<project-key>/sessions/<id>/events.jsonl`; relative paths resolve against `--cwd`), `--temperature <FLOAT>`, `--max-output-tokens <N>`, `--max-steps <N>` (default 0 = unlimited), `--step-timeout <SECS>` (default 300; 0 = no limit), `--context-window <TOKENS>`, `--resume <events.jsonl>`, `--policy-mode <full-access / workspace-write / read-only>` (default `workspace-write`; `full-access` must be requested explicitly — pass `--policy-mode full-access` in headless automation), `--no-verify`, `--no-plan`, `--compact-llm`, `--reasoning-effort <LEVEL>`, `--ptc` (PTC mode, see §3), `--layout-mode <off|warn|enforce|fix>` (layout convention mode, see §3; default follows config → `enforce`), `--cwd <DIR>`.

`te rpc` options: `--provider`, `--model`, `--base-url`, `--policy-mode` (default `workspace-write`), `--context-window`, `--max-steps <N>` (default 0 = unlimited), `--step-timeout <SECS>` (default 300; 0 = no limit), `--reasoning-effort <LEVEL>`, `--no-verify`, `--no-plan`, `--ptc` (PTC mode; can be toggled live with `set_ptc_mode`), `--layout-mode <off|warn|enforce|fix>` (layout convention mode; can be toggled live with `set_layout_mode`), `--cwd <DIR>`, `--resume <SESSION ID OR events.jsonl>`.

`te rpc` protocol (strict JSONL, one complete JSON object per line, stdout carries only protocol records): requests look like `{"id":"1","type":"prompt","text":"..."}`; responses are `{"type":"response","id":"1","command":"...","success":true,...}`; events are `{"type":"event","event":{...}}`, plus `stream_delta`, `approval_request`, `task_update` and `task_delta`. Commands (`type` field): `get_state`, `get_events`, `prompt` (optional `images`), `compact`, `cancel`, `approval_response`, `user_question_response`, `user_question_cancel`, `consent_response`, `search_sessions`, `team_snapshot`, `team_task_create`, `team_task_update`, `team_task_comment`, `team_message_send`, `team_member_read`, `team_mark_read`, `side_question` (`{text}`: ask a question about the current main conversation; streams `side_question_delta` records and answers with `side_question` -> `{answer,cancelled}`; never writes to the main session log), `side_question_cancel`, `side_question_reset`, `set_policy_mode`, `set_reasoning_effort`, `set_max_steps`, `set_step_timeout`, `clear_taint`, `approvals_list`, `approval_revoke`, `item_*`, `task_*`, `shutdown`. Besides `event`, records include `user_question_request` and `consent_request`. `get_state` returns an explicit `phase` (`idle` / `running` / `waiting_approval` / `waiting_input` / `waiting_consent` / `cancelling`) plus `pending_approvals` / `pending_questions` / `pending_consents` snapshots while waits are open.

`te tui` options: `--provider`, `--model`, `--base-url`, `--policy-mode` (default `workspace-write`), `--context-window`, `--no-verify`, `--no-plan`, `--compact-llm`, `--ptc` (PTC mode, see §3), `--layout-mode <off|warn|enforce|fix>` (layout convention mode, see §3), `--cwd`, `--resume <SESSION ID OR events.jsonl>`. In-session commands: `/help`, `/status`, `/mode <m>` (show the policy mode; the mode is fixed at startup by `--policy-mode`), `/clear` (clear the transcript in the full-screen TUI), `/plugin ...` (alias `/plugins`; Claude/Codex plugin commands: `marketplace list|add <owner/repo|url|local-dir>|update|upgrade|remove`, `install|add <plugin>[@marketplace]`, `uninstall|remove`, `enable`, `disable`, `list`, `search`, `help`), `/quit`. Keys: `Enter` submit, `↑ / ↓` history, `PgUp / PgDn` scroll, `End` follow, `Esc` cancel turn, `Ctrl+C` quit; approvals: `o` allow once, `s` allow for session, `a` always allow, `d` deny (optionally type feedback), `← / →` select, `Enter` confirm.

### 6.4 Sessions, trust and diagnostics

- `te sessions list [--json]`: list the sessions under `~/.tea/projects/<project-key>/sessions` (tombstoned sessions are hidden by default) (session id, event count, last seq, last outcome, model, provider, first prompt); legacy `<workspace>/.tea/sessions` sessions are migrated best-effort into `~/.tea` and merged (if migration fails they remain readable in place).
- `te sessions show <SESSION> [--json]`: session summary and event counts per kind; `--json` prints the events as NDJSON lines.
- `te sessions fork <SESSION> --upto <SEQ>`: create a new branch up to and including `--upto` (written under `~/.tea/projects/<project-key>/sessions/<new id>/`).
- `te sessions rewind <SESSION> --to <SEQ>`: create a new branch keeping events up to and including `--to` (written under `~/.tea`).
- `te sessions export <SESSION> [--out <FILE>]`: export a single-file, offline, self-contained HTML session report (default output: workspace `.tea/exports/<SESSION>.html`).
- `te sessions search <QUERY> [--limit 50] [--session <ID>] [--fields title,user,assistant,thinking,tool_name,tool_args] [--within] [--stream] [--json]`: full-text search over all session event logs (`~/.tea` and legacy workspace `.tea/sessions`) backed by the pure-Rust `tea-search` index (whole-word + bigram/trigram, phrase/whole-word/proximity boosts, character-level highlight spans); `--stream` prints NDJSON frames (`session_hits` / `within_session` / `done`), `--json` hits are a superset of the old `SessionHit` shape (`score/title/spans/snippet_start/best_seq/...`).
- `te sessions delete <SESSION> [--timeout <MS>] [--no-cascade] [--json]`: appends `session/deleting` (tombstone) to `sessions/registry.jsonl`, waits for the writer lock `.writer.lock` (default 5000 ms; on timeout returns busy and keeps the tombstone), removes `~/.tea/projects/<project-key>/sessions/<SESSION>` (plus any legacy copy), evicts the search index and appends `session/deleted`; by default it cascades: releases non-done Team tasks owned by `tea:<session>` and leaves the member, cancels orchestrator tasks bound to the session, and removes `agents-state.json` entries (`--no-cascade` skips this). Accepts only a single session id; `--json` prints `{"ok": true, "session": "<id>", "deleted": "<path>", "reclaimed_bytes": N, "waited_ms": N}`.
- `te sessions gc [--json]`: finish pending tombstones (e.g. after a previously busy delete).
- `te team status [--json]`, `te team tasks [--status S] [--owner M] [--mine] [--tag T]`, `te team task create|get|update|comment|claim|done`, `te team message <to> <text>`, `te team inbox [--member M]`, `te team member-read <id>`: read/write the shared Team board at `~/.tea/projects/<project-key>/team/board.jsonl` (`TEA_TEAM_DIR` overrides the directory; the CLI acts as `user`, `--as-member` overrides); `te team setup [--client claude|codex]` prints MCP config snippets and `te team mcp` runs the Team stdio MCP bridge (any MCP client can connect; Tea-managed sessions get `tea_team` injected automatically).
- `te audit status|list [--verdict V]|revoke <kind> <id>|trust <kind> <id> [--hash H|--path P]|rescan <kind> <id> [--path P] [--no-llm] [--provider ...]|scan --path <dir> [--kind skill|plugin|mcp]`: audit ledger (`<config dir>/audit_config.json`) and gate; **the gate is the opt-in `tea-audit` plugin** (standalone Rust crate + prompt + skill in the GitHub repository `plugins/tea-audit/`, not compiled into Tea; not installed or enabled by default — install and enable it explicitly via Settings → Plugins → Security audit plugin, or `te plugins install --name tea-audit` (downloads and compiles the engine with local cargo) → `te plugins enable tea-audit`; `te audit` itself also requires the installed/compiled/enabled plugin). Only while the plugin is installed, its engine compiled and it is enabled do `te skills/plugins install`, `te mcp add`, `plugin_market` and `skill` first use run the audit (skipped for the mock provider); `safe` or `trust` skips further approval, `suspicious`/`malicious` block with reasons + evidence + options. Without the plugin the gates are dormant (prints `audit skipped (tea-audit plugin is not installed/enabled …)`). `te audit status` reports the plugin state; `te audit` subcommands (`scan` / `list` / `trust` …) require the installed, compiled and enabled plugin (otherwise they point to Settings → Plugins).
- `<SESSION>` may be a session id, a path to `events.jsonl`, or a relative path; ids resolve in `~/.tea/projects/<project-key>/sessions/<id>` first, then legacy `<workspace>/.tea/sessions/<id>` (migrated into `~/.tea` on first access; `delete` accepts only a session id).
- `te doctor`: prints the config dir, trust state, effective provider / model / policy_mode, permission rules and persisted grants, verify commands, role models, LSP and toolchain availability, whether each API key is set, the sandbox backend, MCP servers and hooks.
- `te trust status`, `te trust allow [PATH]`, `te trust revoke [PATH]`: manage the trusted workspace list.
- `te approvals list [--json] [--all]`, `te approvals revoke <INDEX>`, `te approvals clear`: manage persisted grants.
- `te taint status [--session <ID OR PATH>] [--json]`, `te taint clear [--session ...] [--reason <TEXT>] [--json]`: inspect or clear session taint.
- `te models --base-url <URL> [--kind openai / anthropic] [--bearer]`: query endpoint models and print JSON; `--bearer` switches Anthropic-style endpoints to Bearer auth; the key comes from the environment.
- `te provider list|set|remove`: manage the shared provider profiles (`providers_config.json`) from the CLI. `set` accepts the key via `--api-key`, `--api-key-stdin`, `TEA_API_KEY`, or the first stdin line when stdin is not a terminal; saved keys are encrypted by default (Windows DPAPI `dpapi:v1:`, Unix 0600) and legacy plaintext entries are atomically rewritten to `dpapi:v1:` on load; `list` shows only masked `key_hint` and whether the stored key is protected, never the raw key. Users may explicitly opt out: top-level `encrypt_secrets = false` in `<config dir>/tea_config.toml`, or env `TEA_SECRETS=plaintext` (`TEA_SECRETS` wins; project config cannot disable encryption; plaintext is saved with a one-time stderr warning, at the user's risk). DPAPI protects files at rest only and cannot defend against malware running as the same logged-in user (it can call the OS decrypt API). MCP OAuth token caches (`mcp-oauth-*.json`) are likewise DPAPI-encrypted (`dpapi:v1:`) on Windows and 0600 on Unix.
- `te balance [--provider ...] [--base-url ...] [--json]`: query the balance (DeepSeek reports it).
- `te mcp list [--json]`: connect to configured, enabled MCP servers and list their tools; `te mcp servers --json` lists config / trusted-project / plugin MCP metadata, and `te mcp test <name> --json` tests one server (even if disabled) and returns its tools.
- `te debug <PROGRAM> --break <PATH:LINE[,COND]> [--stop-on-entry] [--eval <EXPR>] [--args <ARG>] [--adapter <CMD>] [--timeout-secs 30] [--json]`: one-shot DAP debugging; `--break` is repeatable and accepts an expression, `hit=N` or `log=MSG` after the comma.
- `te task dispatch <PROMPT> [--item <ID>] [--item-title <TITLE>] [--title <TITLE>] [--wait] [--isolate / --no-isolate] [--provider ...] [--model ...] [--policy-mode <workspace-write|full-access|read-only> (default `workspace-write`)] [--no-plan] [--no-verify] [--max-steps N] [--ptc] [--layout-mode <off|warn|enforce|fix>] [--json]`: dispatch a task; `--wait` runs it to completion in this process, otherwise it stays queued for the next desktop / RPC session.
- `te task cancel / pause / cleanup`: pausing, cancelling or `cleanup --force` from another window or terminal stops the running agent within about a second; a paused task keeps its input. `cleanup` refuses to remove a worktree with uncommitted files or commits found in no other branch; `--force` removes it anyway.

### 6.5 Examples

```bash
# Environment probe (config, trust, keys, toolchain, sandbox)
te doctor

# Run one task headless (DeepSeek)
export DEEPSEEK_API_KEY=sk-...
te run --provider deepseek --model deepseek-flash --task "Fix the failing test in src/lib.rs"

# Any OpenAI-compatible endpoint + restricted policy + a 30-step budget
te run --provider openai-compatible --base-url http://127.0.0.1:8000 --policy-mode workspace-write --max-steps 30 --task "Summarize this repository"

# Offline mock (no API key; good for checking the install)
te run --provider mock --task "hello"

# Continue a previous session (te run --resume takes an events.jsonl path)
te run --provider deepseek --resume ~/.tea/projects/tea-a1b2c3d4/sessions/ses_abc123/events.jsonl --task "Continue the fix"

# Interactive terminal / resume a session
te tui --provider deepseek
te tui --provider deepseek --resume ses_abc123

# Start the RPC server (what the desktop app does) and send one command
te rpc --provider deepseek --cwd . --resume ses_abc123 --step-timeout 120
echo '{"id":"1","type":"prompt","text":"List the files under src"}' | te rpc --provider mock

# Session management
te sessions list --json --cwd .
te sessions show ses_abc123
te sessions fork ses_abc123 --upto 12
te sessions export ses_abc123 --out report.html
te sessions search "failing test" --limit 20
te sessions delete ses_abc123

# Models, balance, trust and debugging
te models --base-url https://api.deepseek.com
te provider list
te provider set --name openai --kind openai --base-url https://api.openai.com/v1 --model gpt-4o --api-key "$OPENAI_API_KEY"
printf '%s\n' "$API_KEY" | te provider set --name anthropic --kind anthropic --base-url https://api.anthropic.com --model claude-sonnet-5-6 --api-key-stdin
te provider remove openai --json
te balance --provider deepseek
te trust status
te trust allow .
te debug app.py --break app.py:12 --eval "len(items)"

# Full help
te --help
te run --help
```

### 6.6 Config files and directories

- **Tea home `~/.tea`** — a user-folder directory next to `~/.claude` and `~/.codex` (Windows `C:\Users\<name>\.tea`, Linux / macOS `$HOME/.tea`). Override the whole directory with `TEA_CONFIG_DIR`, or set `TEA_HOME` to use `$TEA_HOME/.tea` (tests / isolation). Contents:
  - `tea_config.toml` — user general config (provider, model, role models planner / verifier / summarizer / subagent, `[[permissions]]`, `[[hooks]]`, `[subagent]`, `[verify]`, `[compaction]` (threshold_ratio / headroom_tokens / summary_max_tokens), `[team]` (enabled / auto_nudge), `[ptc]` (enabled / timeout_ms / max_subcalls / max_parallel / max_output_chars), `[layout]` (mode / auto_clean_scratch; the project-level convention lives in a trusted workspace's `.tea/layout.toml`: mode / language / scratch_dir / [dirs] / [allow] / [ignore]), …); a legacy `config.toml` is migrated to this filename on read (the old file is kept).
  - `[[hooks]]` (in `tea_config.toml`) — runs a command on `pre_tool`, `post_tool` or `turn_end`, for example with `event = "pre_tool"`, `matcher = "shell"` and `command = "…"`. The command gets the event as one JSON object on stdin, with the field names of Claude Code hooks (`hook_event_name`, `cwd`, `tool_name`, `tool_input`, `tool_use_id`) and Tea's own event and tool names as values (such as `pre_tool` and `shell`); short commands can read variables such as `TEA_TOOL_NAME` and `TEA_TOOL_ARGS` instead. Hooks of plugins imported from Claude Code get the event, tool and argument names of Claude Code (such as `PreToolUse`, `Bash` and `file_path`) and work as they are. A `pre_tool` hook blocks the call with exit code 2, `{"decision":"block","reason":"…"}` or Claude Code's `permissionDecision`. `TEA_TOOL_ARGS` is not set when the arguments are too long for a variable; a `pre_tool` hook that uses it then blocks the call and says to read stdin. On Windows, characters that `cmd` would act on are written as JSON escapes such as `\u0026` in `TEA_TOOL_ARGS` and as spaces in the other variables.
  - `mcp_config.toml` — dedicated MCP server config (top-level `[[servers]]` with command/args/url/env/headers/pass_env/inherit_env/cwd/timeout_ms/allow_tools/oauth/enabled, …); legacy `[mcp]` / `[[mcp.servers]]` in `config.toml` is migrated automatically; project-level MCP lives in a trusted workspace's `.tea/mcp_config.toml`.
  - `ui_config.json` — desktop settings (theme, language, provider profiles, new-session defaults, prompts, debug breakpoints and watch expressions, …); legacy `native-ui.json` is migrated automatically.
  - `providers_config.json` (provider profiles; `api_key` values are DPAPI-encrypted on Windows with the `dpapi:v1:` prefix and stored with 0600 permissions on Unix; legacy plaintext entries are atomically rewritten to `dpapi:v1:` on load — Unix keeps plaintext JSON with 0600 permissions), `mcp-oauth-*.json` (MCP OAuth token caches; DPAPI-encrypted with `dpapi:v1:` on Windows, 0600 on Unix), `approvals_config.toml` (persisted "always allow" grants), `sources_config.json` (connected repository registry, stored per `skills` / `plugins` scope), `hidden_config.json` (registry of external skills/plugins hidden from Tea), `mcp-market-cache.json` (MCP marketplace catalog cache, 6 h TTL), `audit_config.json` (third-party skill/plugin/MCP audit ledger), `cua_config.json` (Computer Use switch, system-input switch and per-exe-path grants), `agent-sessions/` (ephemeral capability-injection dirs for adopted external agents, cleaned on exit), …. Legacy `providers.json` / `approvals.toml` / `sources.json` / `hidden.json` are migrated on read.
  - `skills/`, `plugins/`, `sources-meta/` (lightweight remote metadata cache per scope / repository id, 6 h TTL), `native-drafts/` (editor drafts), …. `skills/` is Tea's global skills directory and is created automatically on launch; on desktop startup and whenever the Skills list refreshes, skills found in external agent stores (`~/.claude/skills`, `~/.codex/skills`, `~/.agents/skills`, `~/.dsh/skills`, …) are copied into `~/.tea/skills/` for unified management (existing copies are never overwritten, skills removed from Tea are not re-imported, and the external source files always stay untouched).
  - `projects/<project-key>/project.json` (normalized absolute workspace path + key) and `projects/<project-key>/sessions/<session id>/events.jsonl` (all session event logs for that workspace); `projects/<project-key>/sessions/registry.jsonl` (session registration + delete tombstones), `projects/<project-key>/search-index/` (pure-Rust session search index) and `projects/<project-key>/team/board.jsonl` (shared Team board) live under the same project directory. The project key is the workspace folder name (sanitized to lowercase letters, digits, `-`, `_`, at most 40 chars) plus 8 hex digits of a stable FNV-1a hash of the normalized path (canonical, slash-separated, lowercased on Windows), e.g. `tea-a1b2c3d4`.
- **Legacy migration**: the first time `~/.tea` is used, missing files / subdirectories from the legacy config directory (Windows `%APPDATA%\tea`; Linux / macOS `$XDG_CONFIG_HOME/tea` or `~/.config/tea`) are copied once into `~/.tea` (existing `~/.tea` files are never overwritten and the legacy directory is kept; skipped when `TEA_CONFIG_DIR` / `TEA_HOME` is set). Legacy sessions `<workspace>/.tea/sessions/<id>` stay listable, viewable, searchable and resumable, and are migrated best-effort into `~/.tea/projects/<project-key>/sessions/` on first access (the legacy directory is removed after a complete copy; if the workspace or home is read-only the legacy path keeps being read).
- **Workspace `.tea`** (kept per project, not moved with sessions): `.tea/tea_config.toml` (general config, effective once trusted), `.tea/mcp_config.toml` (project MCP config), `.tea/artifacts`, `.tea/exports` (default output of `te sessions export`), `.tea/attachments`, `.tea/MEMORY.md`, `.tea/skills/`, `.tea/orchestrator.json`, `.tea/worktrees/`.
- **Sidecar lookup order** (desktop): `TEA_BIN` → `te` (or `te-<triple>`) next to the desktop executable → `target/debug/te` or `target/release/te` → `PATH`.

### 6.7 Multi-agent control (`te agents` and the desktop Agents view)

`crates/tea-agents` brings Claude Code, Codex, ACP agents and Tea sessions into one control plane. The last icon on the desktop activity rail (**Agents**) opens the fleet list and detail view (timeline, composer, approval cards, **Guide to completion**, new-agent form) without disturbing running Chats.

- **Claude Code** — `te agents list` uses `claude agents --json --all` for live interactive/background sessions (merged with `~/.claude/projects/**/*.jsonl` history). `te agents spawn --provider claude --prompt …` starts a background session; `te agents send <key> …` stops an idle background session and wakes the same session with `--bg --resume <session-id>`; busy sessions queue (`--now` interrupts and sends immediately). Sending to a live interactive session makes Claude start a copy with the full context — the original is never written by Tea.
- **Codex** — controlled through `codex app-server` JSON-RPC (`thread/start`, `thread/resume`, `thread/fork`, `turn/start`, `turn/steer`, `turn/interrupt` + approval replies). External sessions are forked into a Tea-managed copy on first send. When a real `~/.codex` blocks on its cloud-config bundle because of stale ChatGPT credentials, Tea retries with `~/.tea/codex-home` (a private copy of `config.toml` only, no `auth.json`). CLI `spawn` / `send` wait for the turn and print the final answer.
- **ACP agents** — `te agents spawn --provider acp --agent gemini --prompt …` (23 ACP catalog agents: Gemini CLI, OpenCode, Goose, Cline, Cursor, Copilot, Kimi, Droid, Qwen Code, CodeBuddy, Grok, …). `session/request_permission` appears as Approve/Deny cards in the desktop app; a CLI wait only auto-approves with explicit `--auto-approve`. ACP sessions live while Tea is running; interrupt is not exposed yet.
- **Tea sessions** — mirrored read-only into the same list/timeline; continue them in Chats.
- **Capability sharing (MCP / Skills / Plugins / Hooks)** — external agents launched or adopted by Tea (Claude Code / Codex / ACP) automatically receive session-scoped harness capabilities: Tea's configured MCP servers, enabled plugins' MCP servers, and the `tea_harness` bridge (`tea-mcp-bridge`, read-only MCP tools exposing Tea skills / rules / plugins / commands). Injection uses ephemeral files under `~/.tea/agent-sessions/<session>/` cleaned up on session stop / exit / crash; nothing is written to `~/.claude`, `~/.codex`, or project `.claude/.agents/.dsh`. Claude gets `--mcp-config`, `--settings` (hooks) and a temporary `--plugin-dir` (skills / commands); Codex gets per-thread `config.mcp_servers` overrides; ACP gets `session/new` `mcpServers`. Running external Claude / Codex sessions are never killed or interrupted: takeover creates a copy / fork controlled by Tea while the original keeps running (hot-injecting a currently running native session is not supported upstream). Capabilities disappear when the session or Tea exits and never pollute the external agent's native configuration.
- **Auto-guidance** — `te agents guide <key> --goal "…" [--stay]` (or the desktop Guide panel) checks for `[TEA_DONE]` when the agent becomes idle and otherwise sends the next nudge, up to `--max-nudges`.
- **Working indicator** — while an agent is running, the tail of its timeline shows a compact three-dot pulse (brightness travels left to right) and a playful status phrase that rotates every 5 seconds (12 phrases in each of the 7 languages, staggered per agent / session). Chats' busy row uses the same dots and still appends `· step N`; when a streaming reply has reasoning but no answer text yet, the assistant bubble shows the dots too (under its Reasoning header).
- **Catalogs and icons** — Settings → Agents lists 51 supported agents (embedded brand icons, local install/config detection, ACP badge); Settings → Models & API → Provider library lists 59 providers (click to open the editor pre-filled).
- **Files** — `~/.tea/agents-state.json` (directives, Claude background short ids, Tea-owned Codex threads); `~/.tea/codex-home/` (isolated fallback home); `~/.tea/agent-sessions/` (ephemeral capability-injection dirs, automatically cleaned); `tea-mcp-bridge` (read-only harness capability bridge binary installed alongside Tea; override the path with `TEA_BRIDGE_BIN`).
- **Same-file isolation and merge** — in a git repo, `te agents spawn` gives each new agent its own worktree by default (`.tea/worktrees/agents/<id>`, branch `tea/agent-<id>`; disable with `--no-isolate`), leaving the main workspace untouched. `te agents diff <key>` shows the patch, `te agents apply <key>` applies it to a clean main workspace, and `te agents cleanup <key> [--force]` removes the worktree (unmerged branches are preserved; it refuses when there are uncommitted files or commits that are on no branch, unless `--force`). If the opened workspace is a subfolder of the repository, the agent works in the same subfolder of its worktree. `te agents merge <key> [--check CMD]… [--no-commit]` three-way merges the agent branch in a temporary integration worktree, runs CI checks (auto-detected project build/test by default) and only lands it as a real merge commit on main when every check passes and the main workspace is still clean (`--no-commit` leaves unstaged changes; with no `--check` and no detected project plan the CLI refuses to merge unless `--no-detect` is explicit). Several merges may run at once: they take turns, each merged and checked on top of those before it, and one is refused (just retry it) if main gets a new commit during its checks. Later merges auto-combine non-overlapping edits; on a real conflict main is untouched: `te agents sync <key>` merges main into that agent's worktree so conflict markers appear only in the conflicted files, resolve + `git add`, then rerun `te agents merge <key>` (`te agents sync <key> --abort` cancels). `te agents merge --all` merges every finished agent of the current repository in turn: it lists the order and the files that several agents changed, then merges and checks them one by one; a failed check only stops its own agent. Agents with conflicts come last: main is merged into their worktree and the agent is sent a message asking it to resolve them (this uses its tokens; `--no-hand-back` only reports, without touching the worktree or sending anything). Run it again once they are done. Agents that are still working are skipped, the exit code is 1 if an agent could not be merged, and it cannot be combined with `--no-commit`. Two live agents editing the same file in a shared workspace only warn by default (both keep working; no one is paused). Set `TEA_AGENT_CONFLICT_POLICY=pause` to pause/interrupt the later writer; `te agents resume <key>` acknowledges it. Merge uses a real three-way git merge (non-overlapping edits to the same file combine automatically; only real conflicts fail without touching main). Tea's write tools (`write/edit/apply_patch/office/revert/memory`) and the desktop editor take cross-process locks under `<workspace>/.tea/locks/`; shell and external-CLI writes are outside those locks.
