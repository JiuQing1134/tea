# Tessera

**用 Rust 实现的编码与办公 Agent Harness + 纯 Rust 原生桌面 IDE（无 WebView / JavaScript）。**

Tessera 把「可靠执行任务的 agent 内核」与「日常可用的编辑器界面」做在一起：内核负责上下文工程、工具调度、权限审批、验证门禁、安全隔离与事件日志；桌面端是纯 Rust 的原生图形界面（eframe / egui + OpenGL），通过 JSONL RPC 驱动同一个 `tessera` sidecar，提供聊天、文件编辑、终端、搜索与任务编排。仓库里**只有 Rust 代码**（加少量构建脚本）；旧的 React / TypeScript / Tauri 桌面端已整体删除。面向 Rust / Python / C / C++ 项目以及 docx / pptx / xlsx 办公文档；模型侧主适配 DeepSeek，也支持任意 OpenAI-compatible 端点、Anthropic Messages API 与离线 Mock。

> 当前状态：桌面端为纯 Rust 原生界面（`crates/tessera-native`，eframe/egui，无 WebView/JS）；Windows NSIS 安装包由 `cargo xtask package-installer` 生成（见 [RELEASE.md](RELEASE.md) §8–§10）。完整验证记录、配置与已知限制见 [RELEASE.md](RELEASE.md)。

## 目录

- [功能特性](#功能特性)
- [快速上手](#快速上手)
- [构建](#构建)
- [项目结构](#项目结构)
- [验证与实测](#验证与实测)
- [已知限制](#已知限制)
- [文档](#文档)

## 功能特性

### Agent Harness（Rust 内核）

- **多 provider**：DeepSeek（`deepseek-flash` / `deepseek-v4-pro`）主适配，另支持 OpenAI-compatible、Anthropic Messages API 与 Mock；`preset = fast | balanced | ultimate | custom` 角色预设；DeepSeek 余额查询（`tessera balance`）。
- **上下文工程**：缓存稳定的分层 system prompt（L0 静态 → L1 `AGENTS.md` → L1.5 `.tessera/MEMORY.md` → L2 skills 索引 → L3 易变尾部）；token 估算 + usage 校准；结构化压缩（9 段 checkpoint + 证据账本 + 可选 LLM 摘要），支持自动压缩（`auto` / `overflow`）与手动立即压缩（RPC `compact`），`context/snapshot` 让压缩结果跨轮持久；**模型自管上下文**（借鉴 microsoft/FreeHand 的 editable transcript）：`context` 工具让模型 `view` 自己的消息窗口（1-based 编号 / 估算 tokens / 预览 / 受保护标记），用 `drop` 或 `replace`（附摘要）删改旧消息——当前回合受保护、工具调用与结果必须成对编辑、drop 后须保留用户指令，内核二次校验后生效并落 `context/edit` + `context/snapshot{reason:"model"}`，跨 resume / fork 持久。
- **会话**：只追加事件日志 `events.jsonl`（`replay` 崩溃恢复、孤儿工具调用标记）；`sessions list / show / fork / rewind / export / search`（`export` 输出单文件、离线、自包含、无脚本的 HTML 会话报告，本地链接只保留文字）；桌面端会话右键菜单 Fork / Rewind。
- **工具集**：`read` / `write` / `edit` / `apply_patch`（V4A 多文件补丁，先全量校验再落盘，失败回滚）/ `revert`（pre-image 快照）/ `read_handle` / `glob` / `grep` / `shell`（超时杀进程树、输出脱敏、`background=true` 后台任务）+ `job` / `verify` / `memory` / `skill` / `todo` / `web_fetch` / `office_read | create | edit | check` / `debug` / `subagent` / `context`（模型自管上下文：`view` / `drop` / `replace`）。
- **完成门禁与自动验证**：改过文件后 harness 自动调用 `verify`（自动探测 Rust / Python / C / C++ 的 build / test 计划），失败输出回灌模型继续修（每轮 ≤2 次）；另有 `[verify gate]`、可选 LLM verifier 角色、引用存在性检查、scope 审计与循环守卫。
- **权限与审批**：`full-access` / `workspace-write` / `read-only` 三档策略；`[[permissions]]` 规则（allow / ask / deny、`exact`、优先级）；shell 静态解析（危险命令 Deny、动态 / 不可逆 Ask）；测试 / 断言文件写入强制审批；交互审批（once / session / always / deny + feedback）；`approvals.toml` 持久化授权与 TTL；不可记忆请求降级。
- **安全（prompt injection 防护）**：外部内容（`web_fetch`、MCP、命中注入特征的文件读取）包裹不可信信封并触发 **taint**，后续副作用工具升级为一次性审批；注入检测覆盖覆盖式短语、Unicode 双向 / 标签 / 零宽字符与 base64 混淆；`taint status | clear`；工具结果写入日志 / 上下文前做 secret 脱敏。
- **沙箱**：Windows Job Object 杀进程树；Linux `bwrap` 与 Landlock（WSL 实测）；macOS Seatbelt profile（仅单测）；Windows lowbox 低完整性写沙箱（opt-in，`TESSERA_SANDBOX=lowbox`）。
- **LSP 诊断**：rust-analyzer / pyright / clangd 懒启动诊断接入内核（改动文件后发布诊断、错误注入反馈、finalize 拦截）。
- **MCP 客户端**：stdio 与 Streamable HTTP / SSE；OAuth 2.1（PKCE + 动态客户端注册 + token 缓存刷新）；`notifications/tools/list_changed` 热更新；崩溃重启与健康熔断；stdio 子进程最小环境白名单（`pass_env` / `env` / `inherit_env`）。
- **扩展机制**：`[[hooks]]`（`pre_tool` / `post_tool` / `turn_end`，可阻断工具调用）；Skills（内置 catalog + 项目 / 全局 / 插件技能，`.tessera/skills/*/SKILL.md`；`skill` 工具按同样的优先级查找项目 → 全局 `<配置目录>/skills` → 已启用插件技能）；Plugins（skills / hooks / mcp 组合，可启用停用）；`web_fetch`（私网 / 回环地址拦截与 DNS 钉扎）。
- **子代理**：嵌套 `Runner`、独立上下文 / 预算 / 超时 / 子日志、只读默认、深度上限可配；子事件经父日志实时推送（`subagent/event`）；`subagent/ended` 带 token 用量供桌面端展示。
- **调试（DAP）**：`tessera-dap` 客户端 + `debug` 工具 + `tessera debug` CLI + 原生桌面 Debug 面板；Python → debugpy、Rust / C / C++ → lldb-dap；断点（含条件 `condition`、命中次数 `hitCondition`、日志点 `logMessage`）、步进、栈帧、Locals、Evaluate；桌面面板另有断点 gutter / 条件编辑 / F5·Shift+F5·F10·F11 / 监视表达式（持久化、每次停下自动求值）/ 多会话 / 断点实时同步。
- **编排（Items / Tasks）**：持久化 Item / Task，每个 Task 独立会话 + 审批 + 验证报告；信号量并发；git 仓库自动 worktree 隔离（`task diff` / `task cleanup`）；`pause` / `cancel` / `steer`。
- **IDE 工作区能力**：Everything 风格文件索引（watcher 增量）、内容搜索、tree-sitter 精确符号索引（Rust / Python / JS / TS / C / C++ / Go，其余语言正则回退）、历史会话全文搜索。
- **评测**：`tessera-eval` 21 个 mock 场景；`tessera ab` 真实模型 A/B（14 任务、`--repeat`、配对 McNemar / bootstrap 统计、`--full-guard`、weak-mock）。

### 桌面端 IDE（`crates/tessera-native`，纯 Rust 原生界面）

> 本节是桌面端 UI 布局与功能的**单一来源**：[RELEASE.md](RELEASE.md) §8–§15 只保留逐轮变更记录，[crates/tessera-native/README.md](crates/tessera-native/README.md) 只保留 crate 结构、构建测试与实测数据。

**全部用 Rust 重写**：eframe / egui + glow（OpenGL）原生渲染。没有 WebView、HTML、CSS、JavaScript、TypeScript 或 React——应用本体只有一个 Rust 二进制（`tessera-native`），通过 JSONL RPC 驱动 `tessera rpc` sidecar。

- **自绘标题栏（跨平台，按 Tessera 自身功能取舍）**：Windows / Linux 使用无边框窗口，标题栏完全由应用自己绘制——左侧绿色 Tea 品牌图标、居中的**内嵌全局搜索框**（放大镜 + 占位「搜索文件、符号、内容…」；输入后 100ms 防抖，同时搜索 文件 / 符号 / 文本内容 / 历史会话，下拉按 **文件 → 符号 → 内容 → 会话** 分组并带数量，`↑/↓` 选择、Enter 打开、Esc 清空、点击外部关闭；`Ctrl+P` / `Ctrl+Shift+F` / `Ctrl+Shift+O` 聚焦）、右侧**布局开关**（主侧栏 / 终端 / 右侧栏）与最小化 / 最大化 / 关闭按钮。不设照抄 VS Code 的菜单栏，也不再放新建对话胶囊或命令中心（新建对话在左侧对话历史标题旁的 `+`）。拖拽移动、双击最大化、窗口边缘缩放全部通过 egui / winit 的跨平台视口命令实现。**不使用 Windows 原生标题栏着色（DWM caption / text / border 等系统设置）**——第二十轮的 `window_theme.rs`、`set_window_theme` 命令与前端调用已全部删除。macOS 保留系统红绿灯（透明覆盖式标题栏）。四套主题（默认 / 米黄 / 豆沙绿 `#C7EDCC` / 纯黑）同时作用于标题栏与全部界面。
- **窗口行为**：首次打开按所在显示器**工作区**（扣除任务栏 / Dock）的约 86% 尺寸并居中（Windows 用 `SystemParametersInfo(SPI_GETWORKAREA)` + DPI 换算；其它平台回退到后端居中），聊天输入框不会沉到 Windows 任务栏下面；窗口图标使用应用自带图标；Windows 11 通过 DWM 圆角偏好请求圆角窗口（其它系统由窗口管理器决定）；普通 Z 序（不置顶、不抢前台、不锁定鼠标）。
- **布局**：**左侧 = 活动栏（activity rail） + 侧边栏 + 底部对话历史**：最左侧 46px 窄圆角条（与标题栏 Tea 品牌图标同一列、紧贴其下，**始终可见**——折叠侧边栏或窄窗口时仍保留）放着 4 个视图图标：**技能（学士帽）/ 插件 / 文件 / 更改**；当前视图高亮，点击图标切换视图并打开侧边栏，再点一次当前图标折叠侧边栏（VS Code 活动栏习惯）。侧边栏卡片在活动栏右侧（默认宽 240px，可拖 184–360）：头部 = **当前视图标题**（`技能 / 插件 / 文件 / 更改`）+ `↻ 刷新当前视图` → 全高视图内容（技能 / 插件：搜索框 + 列表；文件：文件树；更改：Working / Staged / Branch）→ 底部 `对话 · N` 对话历史（标题旁 `+` **新建对话**、`↻` 刷新；可折叠，收起只剩底部栏；展开约 30%）→ 最底部 `⚙ 设置` 与 `● 本地` 连接指示。主列 = 顶栏（标题、会话 chip、标签页）+ 聊天 / 编辑器 / 终端标签页；**右侧栏默认打开、默认显示「调试」**（标签 `调试 / Items / Activity`，默认宽 300px，可拖 280–460；Items / Activity 含 Problems · Events · Output，Problems 点击跳到文件:行）；**终端 dock 位于右侧栏底部**（可拖拽调高，也可作为编辑器标签打开）。面板、卡片、输入框、弹窗统一使用圆角与留白；所有单行输入框统一为 28px 高的 `text_field`（12.5px / 12px 等宽字，与 28px 按钮同高）；设置卡片标题可点击折叠并记忆折叠状态；设置中主题以各主题画布色的**纯色卡片**显示（无圆圈/色环，选中主色描边 + 对勾）。
- **聊天与 Composer**：流式回答、思考折叠、工具卡（名称 / 状态 / 摘要 / 预览）、Plan 卡、通知、Outcome；每条回答下方用量脚注（输入 / 输出 / 缓存命中% / tok/s / 耗时 / ≈费用 ¥，模型参考价在 `pricing.rs` 维护）；底部一行输入栏：Chat / Task 模式、工作区选择（最近工作区，或点「选择文件夹…」用系统文件夹对话框挑选）、上下文用量环 + 弹层（精确总量 / 估算分类：System、Tools、MCP、Skills、Memory、Messages、剩余空间、自动压缩预留 / 「立即压缩」）、子代理 chip（点开列表：任务、状态、模型、步数、耗时、tokens、只读、最近事件）、活动任务 chip（点开 Items）、模型按钮（`厂商 · 模型`，弹层内切换厂商、**模型下拉列出当前服务商的全部可用模型**（服务商档案保存的模型列表 / DeepSeek `deepseek-flash`·`deepseek-v4-pro` / Mock `mock-agent`·`mock`；无列表时手输）/ 请求地址、列已保存服务商、参考价与上下文窗口、应用到此会话、新建对话、管理服务商…）、发送 / 停止；输入框按 `Enter` 发送、`Shift+Enter` 换行，`↑/↓` 回填已发送的消息（最多 200 条，`↓` 翻过最新一条恢复正在输入的内容）。
- **设置（左侧分类栏 + 右侧内容页）**：外观与语言（四套主题 + 简体中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch）、模型与 API（服务商档案：名称 / 备注 / 官网 / 接口格式 / 认证方式 / 请求地址 / API Key（掩码显示）/ 默认模型 / 获取模型列表 / **可用模型多选（✓ 已选、★ 默认、全选 / 清空，保存后出现在聊天模型下拉里）** / 快速填入）、**提示词（Prompts：新建 / 使用 / 编辑 / 删除）**、新会话设置（策略、plan_first、verify_gate、上下文窗口、默认厂商 / 模型）、工作区信任与生效配置、Host / 余额 / 当前会话。API Key 只保存在本机 `<配置目录>/providers.json`，通过 sidecar 子进程环境变量传递，不进命令行参数。
- **编辑器**：Rust 原生文本编辑器（行号、跳转行、`Ctrl+S` 保存、只读截断保护、轻量词法语法高亮：Rust / Python / JS / TS / C / C++ / JSON / Markdown / Office）；行号槽显示断点并支持点击切换（条件断点显示为琥珀色），对应 Debug 面板与 F5 / Shift+F5 / F10 / F11 / Shift+F11 快捷键；Office 结构预览（docx 段落与表格、pptx 幻灯片、xlsx 表格 + 结构校验横幅）。
- **Debug 面板（DAP，右侧栏默认标签）**：Program / Args / Adapter（留空自动推断 debugpy / lldb-dap）与「启动时暂停」；启动 / 停止、暂停 / 继续 / 单步跳过 / 单步进入 / 单步跳出；断点列表（条件编辑、删除、按路径:行:条件添加）；调用栈（点击切换帧并跳到源码，同时刷新 Locals）；Variables；Evaluate；Watch 监视表达式（随 `native-ui.json` 持久化，每次停下自动求值）；多会话切换；断点修改实时同步到活动会话。DAP 会话在独立的调试工作线程中运行（tokio + `tessera-dap`），不阻塞界面。
- **标题栏全局搜索（取代 Quick Open，`Ctrl+P` / `Ctrl+Shift+F` / `Ctrl+Shift+O` 聚焦）**：一个查询并发四路（文件索引 / 符号索引 / 文本内容 / 历史会话，共用 seq）；下拉按优先级分组：文件（名称精确 > 前缀 > 包含 > 路径包含 > 模糊，再按相关度；最多 8 条）→ 符号（精确 > 前缀 > 包含，再按名称长度；5 条）→ 文本内容（文件:行:列 + 预览；5 条）→ 历史会话（片段；3 条）；`↑↓` 选择并居中滚动、Enter 打开（文件 / 跳行 / 恢复会话）、Esc 清空并关闭、点击外部关闭。
- **Changes / 扩展**：左侧活动栏图标 `文件`（工作区文件树 + 编辑器）与 `更改`（Working / Staged / Branch 的 git diff）；`技能`（学士帽图标）/ `插件`（扩展中心：安装 / 移除 / 启用 / 停用、搜索）。提示词已移入 设置 → 提示词。
- **终端**：同一份常驻 shell（Windows PowerShell / cmd，Unix sh，行式输入输出、历史 `↑/↓`，非 PTY）的两种形态，共用输出与历史：**编辑器「终端」标签页**是全宽控制台页（工具栏：终端标题 + shell 标签 + 工作目录 + 状态点 + 清空 / 启动·停止；大输出区；底部圆角命令输入框；未启动时有空状态与「启动终端」按钮，无工作区时引导「前往对话」选工作区）；**右侧栏底部 dock** 是紧凑形态（同一工具栏 + 单行空状态提示）。错误显示在正文顶部提示条（按宽度截断）不会压住按钮；无工作区提示已本地化。
- **审批**：收到 `approval_request` 弹出模态框（工具、动作、资源、原因、预览），Deny / Deny with feedback / Allow once / Allow for session / Always allow，fail-closed。
- **性能（本机 release 构建实测）**：启动到窗口可见 **~0.5 s**（旧 Tauri 版 ~1.8 s）；**单进程约 190 MB 工作集**（旧 Tauri 版：主进程 + 6 个 WebView2 进程合计 ~392 MB）；可执行文件 25 MB（旧版 38 MB + WebView2 运行时）；事件驱动重绘（终端运行时仅 160ms 轻量轮询）。
- **已知局限**：编辑器有轻量词法语法高亮与断点 gutter，但无 LSP 补全 / 跳转；Debug 面板的条件编辑覆盖 `condition`（`hitCondition` / `logMessage` 在 `debug` 工具与 `tessera debug --break PATH:LINE[,hit=…|log=…]` 中可用）；变量只展开一层；Linux 与 macOS 尚未真机验证（仅在 Windows 11 上测试过）。

### CLI 一览

| 命令 | 说明 |
|---|---|
| `tessera run` | 无头运行单个任务（`--json` 输出 NDJSON 事件；`--provider` / `--model` / `--policy-mode` / `--resume` 等） |
| `tessera tui` | 全屏 ratatui TUI（非 TTY 自动回退行式） |
| `tessera rpc` | JSONL RPC 控制面（桌面端入口） |
| `tessera sessions` | `list / show / fork / rewind / export / search`（`export` 单文件离线 HTML 会话报告） |
| `tessera item` / `tessera task` | 编排 Items / Tasks（`dispatch / list / show / cancel / pause / steer / cleanup / diff`） |
| `tessera debug` | DAP 调试（debugpy / lldb-dap） |
| `tessera search` | `files / content / symbols` 快速搜索 |
| `tessera skills` / `tessera plugins` | `search / list / install / remove`（plugins 另有 `enable / disable`） |
| `tessera trust` | `status / allow / revoke` 工作区信任 |
| `tessera approvals` | `list / revoke / clear` 持久化授权 |
| `tessera taint` | `status / clear` 会话 taint 标记 |
| `tessera mcp` | `list` 连接配置的 MCP 服务器并列出工具 |
| `tessera balance` | DeepSeek 账户余额 |
| `tessera models` | 列出 OpenAI 兼容 / Anthropic Messages 端点暴露的模型（Key 取自环境变量；桌面端「获取模型列表」即调用它） |
| `tessera ab` | 真实模型 / 弱模型 A/B 基准 |
| `tessera doctor` | 环境探针（配置、信任、沙箱、MCP、hooks、LSP、工具链） |

## 快速上手

```bash
# 1) 无需 API Key：Mock 模型跑一轮
cargo run -p tessera-cli -- run --provider mock --task "hello"

# 2) DeepSeek（OpenAI-compatible；密钥只从环境变量读取）
export DEEPSEEK_API_KEY=sk-...          # 或 TESSERA_API_KEY
cargo run -p tessera-cli -- run --provider deepseek --model deepseek-flash --task "修复 src/lib.rs 的测试失败"
cargo run -p tessera-cli -- tui --provider deepseek

# 3) Anthropic Messages API
export ANTHROPIC_API_KEY=...
cargo run -p tessera-cli -- run --provider anthropic --model <model-id> --task "..."

# 4) 任意 OpenAI-compatible 端点
cargo run -p tessera-cli -- run --provider openai-compatible --base-url http://127.0.0.1:8000 --task "..."

# 5) 环境探针 / 账户余额
cargo run -p tessera-cli -- doctor
cargo run -p tessera-cli -- balance --provider deepseek
```

- 会话日志默认写入 `<workspace>/.tessera/sessions/<session_id>/events.jsonl`，artifact 写入 `<workspace>/.tessera/artifacts`。
- 用户配置位于 Windows `%APPDATA%\tessera\config.toml`、Linux / macOS `~/.config/tessera/config.toml`（可用 `TESSERA_CONFIG_DIR` 覆盖）；项目 `.tessera/config.toml` 只在 `tessera trust allow` 信任工作区后生效。配置项（角色模型、`[[permissions]]`、`[[mcp.servers]]`、`[[hooks]]`、`[subagent]`、`[verify]` 等）见 [RELEASE.md](RELEASE.md)。

## 构建

### 环境要求

- **Rust**：仓库不再内置任何机器相关的工具链/路径配置——`.cargo/config.toml` 只保留可移植的 `xtask` 别名，仓库也没有 `rust-toolchain.toml` 钉死版本；任何装了 stable Rust（MSVC 或 GNU 工具链）的机器都可直接 `cargo build` / `cargo test` / `cargo xtask`。
  - **Windows GNU 逃生门（作者本机，不在仓库里）**：没有 MSVC Build Tools 的 Windows 机器把机器相关设置放进用户级 `$CARGO_HOME/config.toml`（例如 `[build] target-dir = "C:/tessera-target"`、`rustflags = ["--sysroot=C:/rust-gnu", "-L", "C:/rust-dlltool/winapi-libs"]`、`[env] CC_x86_64_pc_windows_gnu` / `AR_x86_64_pc_windows_gnu` 指向 zig 包装器），并用 `rustup override set 1.99.1-x86_64-pc-windows-gnu` 为仓库目录指定 GNU 工具链、把 `C:/rust-dlltool` 与 `C:/rust-gnu/bin` 加入 `PATH`（`dlltool.exe` 链接时需要用）。这些改动只影响本机用户配置，不影响仓库可移植性。
- **Python 3**（仅 `tessera ab` 的 Python 任务目标需要 `python` 在 PATH；构建、测试、打包、发布工具全部是 Rust）。
- **不再需要 Node.js / WebView2**：桌面端是纯 Rust 原生应用（eframe / egui + glow / OpenGL）。运行需要可用的 OpenGL 驱动与系统字体（Windows 微软雅黑 + Malgun Gothic + Segoe Script；macOS PingFang + AppleSDGothicNeo；Linux Noto CJK —— 启动时探测系统字体文件，缺失时退回 egui 内置字体）。
- 仓库里**没有 shell / PowerShell / Python 脚本**：开发者与 CI 任务全部由 `cargo xtask`（`crates/tessera-xtask`）提供（`.cargo/config.toml` 已配置 `xtask` 别名）。Windows GNU 工具链需要的 `dlltool` 等目录由 xtask 自动加入子进程 PATH。

### 快速构建（TL;DR）

```bash
cargo build --release -p tessera-cli          # -> C:/tessera-target/release/tessera.exe
cargo build --release -p tessera-native       # -> C:/tessera-target/release/tessera-native.exe
cargo xtask package-installer                 # 生成 release/Tessera_0.1.0_x64-setup.exe + SHA256SUMS.txt（需 NSIS makensis）
cargo xtask release-check                     # 一键离线门禁：workspace 测试 / eval / CLI 冒烟 / 原生 UI 测试
cargo xtask weak-proxy 11435                  # 弱模型工具调用格式修复代理（A/B 用）

# 运行原生桌面端（sidecar 解析顺序：TESSERA_BIN > 可执行文件同目录 > target/{debug,release} > PATH）
TESSERA_BIN=C:/tessera-target/release/tessera.exe C:/tessera-target/release/tessera-native.exe
```

### 1. 构建 CLI / Rust workspace

```bash
cargo build --release -p tessera-cli
cargo test --workspace          # 546 个用例（含 tessera-host 12、tessera-native 31、tessera-xtask 8）
cargo run -p tessera-eval       # 21 个 mock 场景
```

依赖已在本机缓存时可加 `--offline`。

### 2. 构建原生桌面端（`crates/tessera-native`）

```bash
cargo build --release -p tessera-native      # 优化 + strip，产物约 25 MB；build.rs 用 windres 嵌入 exe 图标
cargo test -p tessera-native                 # 31 个用例：主题 / 状态机 / i18n / diff / pricing / 语法高亮 / DAP 调试引擎（tessera-fake-dap 端到端）/ 统一搜索排序 / 无头 UI 流程
cargo xtask make-icon                        # 重新生成绿色 "Tea" 艺术字图标（icons/*.png + icon.ico）
```

- `tessera-native` 通过 `tessera-host` 复用桌面宿主能力（工作区文件读写、`tessera rpc` 参数构建、服务商档案、Office 预览）。
- 无头 UI 测试（`ui_tests.rs`）用合成的 egui 事件驱动真实 `ui::draw`（标题栏布局开关、`Ctrl+P` 聚焦标题栏搜索框 → 输入 → 下拉（文件 + 内容分组高度）→ Enter 打开、左侧活动栏 `技能 / 插件 / 文件 / 更改` 图标切换与「点击当前图标折叠侧边栏」、窄窗下活动栏仍可打开侧边栏浮层、对话历史 `+` 新建对话与折叠/展开、设置分类行与 `Ctrl+,`、设置第三行 → 提示词、文件打开 / `Ctrl+S` 保存、Composer 输入、右侧默认调试标签与断点增删改、右侧 Items / Activity 标签、终端无工作区本地化错误、设置卡片折叠），**不移动系统鼠标、不抢焦点**；`debug.rs` 单元测试用 `tessera-fake-dap` 跑通启动 → 命中断点 → 帧 / Locals / Watch → Evaluate → 单步 → 实时断点同步 → 终止。
- 运行数据：主题 / 语言 / 面板宽度 / 最近工作区 / 服务商状态保存在 `<配置目录>/native-ui.json`；服务商档案在 `<配置目录>/providers.json`（与 CLI 共用配置目录，可用 `TESSERA_CONFIG_DIR` 覆盖）。
- 图标：绿色圆角瓦片 + 手写体（艺术字）"Tea"（系统脚本字体，Segoe Script 等）——由 `cargo xtask make-icon` 用 Rust（ab_glyph + image）生成，exe 资源 / 窗口 / 安装器 / 界面品牌瓦片共用。安装器升级时会清理旧 Tauri 版留下的 `tessera-desktop.exe` / `WebView2Loader.dll` / 旧开始菜单快捷方式，并（重新）创建指向 `tessera-native.exe` 与 `tessera.ico` 的桌面与开始菜单快捷方式——从旧版升级后桌面图标即变为绿色 Tea。安装器界面本身也做了绿色主题美化（mint 头部条 + 手写 Tea 品牌位图、渐变欢迎/完成侧栏、本地化欢迎/完成文案、完成页「立即运行 Tessera」+ 仓库链接、HiDPI 清单）；位图由 `cargo xtask make-installer-art` 用 Rust 生成。

## 项目结构

```
crates/
  tessera-protocol      消息 / 工具 / 事件 / Usage 类型，事件日志与脱敏
  tessera-llm           Provider trait；DeepSeek / OpenAI-compatible、Anthropic、Mock；SSE、余额
  tessera-tools         内置工具（read / write / edit / apply_patch / shell / verify / web_fetch / office / debug / memory / job…）与沙箱
  tessera-policy        权限策略引擎与 shell 静态分析
  tessera-context       系统提示组装、规则 / 记忆 / 技能发现、token 计量、压缩与 checkpoint
  tessera-session       derive_messages / resume_state / fork
  tessera-core          Runner 内核（工具调度、门禁、审批、taint、hooks、子代理、压缩）
  tessera-runner        Rust / Python / C / C++ verify 计划探测
  tessera-lsp           LSP 客户端与诊断提供者（含测试替身 tessera-fake-lsp）
  tessera-dap           DAP 客户端与测试替身 tessera-fake-dap
  tessera-mcp           MCP stdio / Streamable HTTP / OAuth 2.1 客户端（含测试替身 tessera-fake-mcp）
  tessera-office        docx / pptx / xlsx 原生读写与结构校验
  tessera-orchestrator  Items / Tasks 编排与 git worktree 隔离
  tessera-workspace     文件 / 内容 / 符号 / 会话索引、Skills 与 Plugins 管理
  tessera-config        分层配置、工作区信任、持久化授权
  tessera-rpc           JSONL RPC 服务
  tessera-eval          mock 场景评测
  tessera-cli           CLI：run / rpc / tui / sessions / item / task / debug / search / ab / doctor …
crates/tessera-host    桌面宿主共享模块（工作区 fs、sidecar 参数、服务商档案、Office 预览）
crates/tessera-native  纯 Rust 原生桌面 UI（eframe/egui，自绘标题栏，无 WebView/JS）
crates/tessera-xtask   Rust 开发/CI 任务：release-check / package-installer / weak-proxy / make-icon
fixtures/rust-app       Rust 样例项目（LSP 测试）
docs/reports/           A/B 实测报告归档与索引（docs/reports/README.md）
RELEASE.md              发布说明、配置速查、验证清单、已知限制、故障排查
```

## 验证与实测

- 最近一次全量验证（第三十轮）：Rust workspace **546** 用例（tessera-native 31、tessera-xtask 8、tessera-host 12）、`tessera-eval` **22/22**（新增 `no_verify_plan_is_not_applicable`）、`cargo xtask release-check` 通过（`RELEASE CHECK PASSED`）。第三十轮覆盖外部审查 P1/P2 修复（见 [RELEASE.md](RELEASE.md) §16 与 `TESSERA-PLAN.md` §14 清单）。旧 React 前端与 Tauri host 的 node/host 测试已随代码删除。
- 原生桌面端（release 构建，Windows 11 / 1920×1080 @125%）：启动到窗口可见 ~536 ms；空闲工作集 189.7 MB / 私有 244.2 MB / 22 线程 / 1 个进程；对照上版 Tauri 构建同一时刻 1801 ms、392.5 MB 工作集、251 MB 私有（7 个进程，含 6 个 WebView2）；窗口初始位置 135,71–1786,949（在 1920×1080 内、底边高于任务栏）；窗口图标已设置（WM_GETICON 非 0）；Windows 11 圆角偏好 = ROUND (2)。
- 真实环境实测：DeepSeek `deepseek-flash` A/B（14 任务，含配对 McNemar / bootstrap 统计）；真实 LSP（rust-analyzer / pyright）；WSL2 Ubuntu 24.04 的 bwrap / Landlock 与 lldb-dap；Windows 真实 debugpy 调试与 PowerShell / cmd 终端；NSIS 安装包静默安装、启动、卸载冒烟。
- 如实结论：DeepSeek 上 baseline 与 tessera 在 14 任务中均为 42/42（天花板效应），`--full-guard` 下 harness 有额外 token / 步数 / 耗时成本；无 approver 的 guard-off 轮次因 Ask fail-closed 反而更低；真实弱模型（Qwen2.5-Coder-3B）小样本差异不显著（Fisher p≈0.53）——不宣称通用成功率提升。详见 [docs/reports/README.md](docs/reports/README.md) 与 [RELEASE.md](RELEASE.md)。

## 已知限制

- Windows 安装包**未签名**（无证书；可信代码签名按用户要求放弃，不再提供签名脚本）。
- 桌面终端面板**不是 PTY**（无 ANSI 全屏程序、Ctrl+C、resize）；PowerShell / cmd（Windows）或 sh（Unix）行式管道；终端位于右侧栏底部 dock 或编辑器标签。
- 原生桌面端 Debug 面板已实现（Program/Args/Adapter、gutter 断点、条件断点、F5/Shift+F5/F10/F11/Shift+F11、调用栈、变量、求值、监视持久化、多会话、断点实时同步）；界面条件编辑只覆盖 `condition`（hitCondition / logMessage 见 `debug` 工具与 CLI）；变量只展开一层；编辑器有轻量词法语法高亮、无 LSP 补全；Linux 与 macOS 未经真机验证。
- 窄窗口（< 860px）下左右面板以浮层抽屉打开，聊天与输入框保持全宽；最小窗口 1000×640。
- 确定性自动验证默认开启；LLM verifier 默认关闭（配置 `verifier_model` 或 `verifier_enabled=true` 才启用）。
- 沙箱：Windows lowbox 只限制写入且默认关闭（opt-in）；macOS Seatbelt 仅单测、未真机验证；Linux bwrap / Landlock 在 WSL 验证；hooks 与桌面终端不走沙箱。
- MCP OAuth 的机密客户端 / 公网 HTTPS IdP / 真实浏览器拉起未实测；stdio 子进程仅做环境变量白名单，不是文件系统隔离。
- 调试面板变量只展开一层；未做单独的「列断点」视图（断点显示在 Debug 面板列表与编辑器 gutter）；hitCondition / logpoint 未做成桌面界面的编辑项（工具与 CLI 已支持）；监视表达式已持久化；多会话保存在调试工作线程内存中，应用退出即结束。
- 主题：4 套内置配色（默认 / 米黄 / 豆沙绿 / 纯黑）；豆沙绿为绿阶调色（画布 `#C7EDCC`）；纯黑为深色主题；所有界面（含标题栏）由 Rust 原生界面按主题自绘，不使用 Windows 原生标题栏着色；窗口圆角在 Windows 11 由 DWM 圆角偏好请求、macOS 由系统提供、其它平台取决于窗口管理器；Windows 10 下为直角窗口。主题与界面状态保存在本机 `<配置目录>/native-ui.json`。
- 模型与 API：服务商档案保存在本机 `providers.json`（明文 JSON，仅当前 Windows 用户可读，未做系统凭据加密）；API Key 不经 IPC 回传前端，也无法在编辑时回显（编辑留空即保留原 Key，「复制」按钮只复制本次输入内容）；「获取模型列表」依赖端点提供 `/models` 或 `/v1/models` 且接受该 Key；服务商档案只在输入框模型按钮中选中后生效；Anthropic 的 `Authorization: Bearer` 认证通过环境变量 `TESSERA_ANTHROPIC_AUTH=bearer` 传给 sidecar。
- 模型自管上下文 `context` 工具只编辑模型可见的消息范围（系统提示不可改；当前回合受保护；每步最多一次编辑；节省 tokens 为估算；被删消息仍留在事件日志中，仅通过 `context/snapshot` 改变后续投影）；桌面模型选择器的参考价为手工维护的 CNY 参考值（未知模型不显示价格）；「应用到此会话」以同一会话 id 重启 sidecar 恢复（历史保留，旧进程内后台 job / 调试会话不保留，运行中的回合会拒绝切换）；`sessions export` 为静态页面（不含子代理子日志）。
- 更多限制逐条列于 [RELEASE.md](RELEASE.md) §6，桌面端细节见 [crates/tessera-native/README.md](crates/tessera-native/README.md)。

## 文档

- [RELEASE.md](RELEASE.md) — 快速上手、配置速查、A/B 实测结果、RC 检查表、打包 / 签名 / 校验、已知限制、故障排查
- [crates/tessera-native/README.md](crates/tessera-native/README.md) — 原生桌面端架构、模块、验证记录
- [docs/reports/README.md](docs/reports/README.md) — 真实模型 / 弱模型 A/B 实测报告索引（7 份报告归档于 `docs/reports/`：`AB-REPORT-run1.md`、`AB-REPORT-run2.md`、`AB-REPORT.md`、`AB-REPORT-weak-run1.md`、`AB-REPORT-weak.md`、`AB-REPORT-r10.md`、`AB-REPORT-r10-noguard.md`）

## 许可证

MIT（见 [LICENSE](LICENSE)）。
