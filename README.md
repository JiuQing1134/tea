# Tessera

**用 Rust 实现的编码与办公 Agent Harness + 可安装的 Tauri 2 桌面 IDE。**

Tessera 把「可靠执行任务的 agent 内核」与「日常可用的编辑器界面」做在一起：内核负责上下文工程、工具调度、权限审批、验证门禁、安全隔离与事件日志；桌面端通过 JSONL RPC 驱动同一个 `tessera` sidecar，提供聊天、文件编辑、调试、终端、搜索与任务编排。面向 Rust / Python / C / C++ 项目以及 docx / pptx / xlsx 办公文档；模型侧主适配 DeepSeek，也支持任意 OpenAI-compatible 端点、Anthropic Messages API 与离线 Mock。

> 当前状态：发布候选（RC）。Windows NSIS 安装包可构建（未签名）；预构建产物（Windows 安装包与独立 CLI）见 [Releases](https://github.com/JiuQing1134/tessera/releases)。完整验证记录、配置与已知限制见 [RELEASE.md](RELEASE.md)。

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
- **扩展机制**：`[[hooks]]`（`pre_tool` / `post_tool` / `turn_end`，可阻断工具调用）；Skills（内置 catalog + 项目 / 全局 / 插件技能，`.tessera/skills/*/SKILL.md`）；Plugins（skills / hooks / mcp 组合，可启用停用）；`web_fetch`（私网 / 回环地址拦截与 DNS 钉扎）。
- **子代理**：嵌套 `Runner`、独立上下文 / 预算 / 超时 / 子日志、只读默认、深度上限可配；子事件经父日志实时推送（`subagent/event`）。
- **调试（DAP）**：`tessera-dap` 客户端 + `debug` 工具 + `tessera debug` CLI；Python → debugpy、Rust / C / C++ → lldb-dap；断点（含条件）、步进、栈帧、Locals、Evaluate。
- **编排（Items / Tasks）**：持久化 Item / Task，每个 Task 独立会话 + 审批 + 验证报告；信号量并发；git 仓库自动 worktree 隔离（`task diff` / `task cleanup`）；`pause` / `cancel` / `steer`。
- **IDE 工作区能力**：Everything 风格文件索引（watcher 增量）、内容搜索、tree-sitter 精确符号索引（Rust / Python / JS / TS / C / C++ / Go，其余语言正则回退）、历史会话全文搜索。
- **评测**：`tessera-eval` 21 个 mock 场景；`tessera ab` 真实模型 A/B（14 任务、`--repeat`、配对 McNemar / bootstrap 统计、`--full-guard`、weak-mock）。

### 桌面端 IDE（`apps/desktop`）

Tauri 2 host（Rust）+ React 19 / TypeScript（strict）+ esbuild + CodeMirror 6 编辑器，通过 JSONL RPC 驱动 `tessera rpc` sidecar。

- **布局（Goose 式左侧栏）**：52px 活动栏（Search / Changes / Files / Debug / Skills / Prompts / Plugins / Settings）+ 可拖拽调宽并记忆的左侧栏（默认 212px，范围 168–340）：**会话列表常驻下方，功能视图（搜索 / Changes / 文件树 / Debug / Skills / Prompts / Plugins）展开在上方**，再次点击当前功能图标（或 Chat 开关）即可收起功能视图；顶部栏有左右面板开关与终端开关；右侧栏（Items / Activity + 底部终端 dock，默认收起，范围 220–420）**各标签统一宽度**；无窗口底部状态栏；折叠状态与面板宽度本地持久化，双击拖拽手柄复位；窄屏（< 860px）左右抽屉改为浮层覆盖，聊天与输入框始终占满宽度。
- **聊天**：流式回答、推理折叠、工具卡、Plan / Verify / Outcome 卡、每条回答统计脚注（输入 / 输出 / 缓存命中% / tok/s / 耗时 / 估算费用）、紧凑欢迎页。
- **Composer（一行底栏）**：输入框内部底栏集成 Chat / Task 模式、工作区 chip（最近工作区切换）、上下文用量环 + Context usage 弹层（精确总量 + 估算分类 + 「立即压缩」按钮）、子代理 chip（实时事件列表与详情，有子代理时出现）、活动任务 chip；**右下角模型按钮显示当前 `厂商 · 模型`**，点开一行切换厂商与模型（OpenAI-compatible / Anthropic 时才多一行 Base URL，并显示当前策略与「全部设置…」入口；下方显示所选模型的参考价（元 / 百万 tokens：输入 / 缓存读 / 缓存写 / 输出）与上下文窗口；所选与当前会话不同时提供 **应用到此会话**（以同一会话恢复并切换模型）与 **新建对话**）；策略、上下文窗口、Planner 预处理、停止前验证门禁在 **Settings → 新会话设置**；未连接时发送消息自动启动会话；`@` 文件引用。
- **会话**：左侧栏下方的紧凑单行会话列表（标题 + 时间）+ 新建对话按钮 + 右键菜单（恢复 / Fork… / Rewind… / 复制 session id）；会话历史搜索。
- **编辑器**：CodeMirror 6（语法高亮、补全、搜索、折叠、`Mod-s` 保存、跳转行列）、文件树、Problems / Events / Output、Office 文件结构预览（docx / pptx / xlsx）。
- **终端**：右侧面板底部终端 dock 或编辑器终端标签双形态（同一持久 shell 不重启）；PowerShell / cmd；`Ctrl` + 反引号键或顶栏终端图标切换；拖拽调高 dock。**不是 PTY**（行式 stdin / stdout，仅 Windows host）。
- **Debug 面板**：左侧栏上方功能视图（与其它视图统一宽度）；DAP Launch、多会话 chip、断点（`path:line`、gutter 点击、条件断点）、Continue / Next / Step In / Step Out / Pause、Call Stack、Variables、Evaluate / Watch、Output；F5 / Shift+F5 / F10 / F11 快捷键、停止行高亮、实时断点同步。
- **搜索与审查**：Quick Open（`Ctrl+P`，含 `@` 符号模式）、Find in Files（`Ctrl+Shift+F`）、Search 的 Files / Symbols / Sessions 三标签、Changes / Diff 审查（Working / Staged / Branch，行级 review note 注入 composer；窄栏内横向滚动）。
- **扩展管理**：Skills / Plugins 管理器（搜索、安装、启用 / 停用、删除、详情）；Prompts 面板（本地常用提示词，一键插入）。
- **多语言**：简体中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch 自由切换（Settings），技术名词保留英文。
- **主题（护眼 + 纯黑）**：Settings → 外观与语言 →「主题」可切换 **默认 / 米黄 / 豆沙绿 / 纯黑** 4 套配色——画布、卡片、边框、文字、强调色、聊天气泡、按钮、品牌瓦片与 CodeMirror 编辑器（背景 / 行号 / 当前行 / 选区 / 补全弹窗 / 语法高亮）全部跟随；切换立即生效并记住在本机（`tessera.ui.theme.v1`），首帧前即应用避免闪色。**豆沙绿**以经典护眼绿 `#C7EDCC` 为画布，并按 VS Code 主题的 chrome/editor 分层思路给出同色系深浅阶梯（活动栏 `#a9d7b0` → 侧栏/右栏 `#b6e0bb` → 画布 `#c7edcc` → 卡片/输入框/弹窗 `#d6f0d9`），不再有近白色面板；**纯黑**为 OLED 纯黑深色主题（画布 `#000`、中性深灰表面、浅色文字与暗色语法高亮、`color-scheme: dark`）。原生窗口标题栏也随主题着色（Windows 11 DWM：默认 `#eff3f8` / 米黄 `#eee3cc` / 豆沙绿 `#b6e0bb` / 纯黑 `#000` + 深色模式白色窗口按钮；Windows 10 仅纯黑切换深色标题栏）。
- **设置中心**：Settings 弹窗改为「分类入口 + 子页面」——入口页列出 5 个分类按钮（外观与语言 / 模型与 API / 新会话设置 / 工作区信任与配置 / Host、余额与当前会话），点击进入对应子页（带返回按钮），不再把所有卡片堆在一屏。**模型与 API** 页可添加/编辑/删除服务商档案：名称、备注、官网链接、API Key（密码框 + 显示/隐藏切换 + 复制已输入内容）、请求地址、高级选项（接口格式 Anthropic Messages / OpenAI 兼容、Anthropic 认证方式 `x-api-key` 或 `Authorization: Bearer`、默认模型、获取模型列表、快速填入 Anthropic / OpenAI / DeepSeek 预设），参考常见 API 中转配置界面。**API Key 保存在本机**（`<配置目录>/providers.json`，如 `%APPDATA%\tessera\providers.json`），界面只显示 `sk-…末4位` 掩码，原始 Key 不经 IPC 回传前端；会话启动时宿主侧解析档案并通过子进程环境变量 `TESSERA_API_KEY` 传给 sidecar（不进命令行参数）。模型按钮的服务商下拉会列出已保存服务商（`profile:<id>`），选中后显示请求地址与 Key 状态并提供「管理服务商…」入口；`tessera models --kind openai|anthropic --base-url URL [--bearer]` 用环境变量里的 Key 调端点 `/models` 列出模型（`/v1/models` for Anthropic）。
- **浏览器 Mock 模式**：不启动 sidecar 也能在浏览器里体验完整流程（虚拟工作区、模拟 turn、审批、子代理事件、页内 DAP、office 预览）；**界面随浏览器窗口大小自动重排**（面板宽度随断点收窄，< 860px 时左右抽屉自动收起并以浮层打开、主区与输入框始终全宽、Settings 单列）。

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

- **Rust**：`rust-toolchain.toml` 固定 `1.99.1-x86_64-pc-windows-gnu`；`.cargo/config.toml` 固定了作者 Windows GNU 机器上的 sysroot 与 C 编译器路径（`C:/rust-gnu`、`C:/rust-dlltool/winapi-libs`、`C:/rust-zig`）。**在其它机器或其它平台构建前，请先修改或删除这两个文件**（工具链改为本机 stable / MSVC 或系统 GNU 工具链，移除 `C:/...` 路径与 `CC_*` / `AR_*` 覆盖）。
- **Node.js 20+**（桌面端前端构建与测试；本机验证 v24）。
- **Python 3**（部分脚本与 A/B 任务；`tessera ab` 的 Python 任务需要 `python` 在 PATH）。
- **桌面端**：Tauri 2 系统依赖（Windows 需 WebView2 Runtime，Win11 自带；Linux 需 WebKitGTK 等系统库）。打包 NSIS 安装包需联网下载 `@tauri-apps/cli@2.13.1` 与 NSIS。

### 快速构建（TL;DR）

```bash
# 1) CLI / workspace
cargo build --release -p tessera-cli

# 2) 桌面前端 → 桌面 host（作者 Windows GNU 环境；其它环境见下文）
(cd apps/desktop && npm ci && npm run build)
bash apps/desktop/scripts/build-host.sh

# 3) Windows NSIS 安装包（需网络，输出到 apps/desktop/release/）
bash apps/desktop/scripts/package-installer.sh
```

### 1. 构建 CLI / Rust workspace

```bash
cargo build --release -p tessera-cli     # -> target/release/tessera(.exe)
cargo test --workspace                   # 374 个用例
cargo run -p tessera-eval                # 21 个 mock 场景
```

依赖已在本机缓存时可加 `--offline`。

### 2. 构建桌面前端

```bash
cd apps/desktop
npm ci
npm run build          # esbuild -> dist/js/editor-bundle.js + dist/js/app-bundle.js（产物不入库）
npm run typecheck
node --test            # 61 个用例
```

浏览器 Mock 模式（无需 Tauri / sidecar；需先执行上面的 `npm ci && npm run build`，两个 bundle 不入库）：

```bash
python -m http.server 4173 --directory dist
# 打开 http://127.0.0.1:4173/
```

### 3. 构建桌面 host（Tauri 2）

`apps/desktop/src-tauri` 是独立 workspace；编译时会把 `apps/desktop/dist`（先执行上一步前端构建）嵌入 host。`dist/` 没有 devUrl，改前端后需重新构建 host。

**Windows GNU 脚本（作者环境，离线）：**

```bash
bash apps/desktop/scripts/build-host.sh      # 构建 sidecar + host
TESSERA_BIN="C:/tessera-target/debug/tessera.exe" "C:/tessera-target/debug/tessera-desktop.exe"
bash apps/desktop/scripts/test-host.sh       # host 16 个用例
```

**Windows NSIS 安装包：**

```bash
bash apps/desktop/scripts/package-installer.sh
# 输出 apps/desktop/release/Tessera_0.1.0_x64-setup.exe 与 SHA256SUMS.txt
```

该脚本会：release 构建 `tessera` CLI → 暂存为 `src-tauri/binaries/tessera-x86_64-pc-windows-gnu.exe`（Tauri `externalBin` sidecar）→ `npx --yes @tauri-apps/cli@2.13.1 build --bundles nsis` → 复制安装包并生成校验和。正式产物未签名；签名脚本见 `scripts/sign-installer.ps1`。

**其它环境：** 脚本（`scripts/env.sh`、`.cargo/config.toml`）硬编码了作者机器的 `C:/rust-gnu`、`C:/rust-dlltool`、`C:/rust-zig`、`C:/msys2-binutils/.../windres.exe`。在标准 Tauri 2 环境（MSVC 或系统 GNU 工具链 + Tauri 系统依赖）中，可先按上文构建前端与 `tessera` sidecar 并复制为 `src-tauri/binaries/tessera-<target-triple>(.exe)`，再在 `apps/desktop` 运行 `npx @tauri-apps/cli@2.13.1 build --bundles nsis`（Linux / macOS 换成对应 bundle 目标）。

<details>
<summary>作者 Windows GNU 工具链（无 MSVC Build Tools）详细准备</summary>

1. 安装 rustup 工具链 `1.99.1-x86_64-pc-windows-gnu`；`C:\rust-gnu` 是指向该工具链目录的 junction（ASCII 路径，绕开 GNU ld 无法读取中文用户名路径的问题）。
2. rustup 的 `self-contained` 目录缺 `as.exe`（`dlltool` 生成 import library 时需要）：从 MSYS2 binutils 把 `as.exe` 放到 `C:\rust-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained\as.exe`（依赖 DLL 位于 PATH 的 `/ucrt64/bin`）；`C:\rust-dlltool` 另存一份 `as.exe` / `dlltool.exe`。
3. ratatui / crossterm 引入的 `winapi-x86_64-pc-windows-gnu 0.4` import libs 位于 cargo registry 的中文用户名路径下（GNU ld 打不开）→ 复制到 `C:/rust-dlltool/winapi-libs`，`.cargo/config.toml` 的 `-L` 指向该目录。
4. C 编译器（tree-sitter 语法需要）：`ziglang` 安装在 `C:/rust-zig/ziglang`，`C:/rust-zig/bin/zigcc.exe` 包装为 `zig cc -target x86_64-windows-gnu -fno-sanitize=all`（剥掉 cc-rs 传入的 `--target=...`），另有 `zigar.exe`；`.cargo/config.toml [env]` 已设 `CC_x86_64_pc_windows_gnu` / `AR_x86_64_pc_windows_gnu`。
5. 桌面 host 资源编译需要 `windres`（rustup GNU 工具链不带）：从 MSYS2 binutils 解出到 `C:/msys2-binutils/extract/mingw64/bin/windres.exe`；该 windres 会用 `gcc -E` 预处理 `.rc`，因此 `apps/desktop/scripts/env.sh` 用 `scripts/windres-shim/pp.py` 生成透传 `gcc.bat`，并通过 `RC` 与转换后的 POSIX `PATH` 注入（不要裸跑 `cargo build` 构建 host）。
6. 手动运行 cargo 时的环境：
   ```bash
   export PATH="/c/rust-gnu/bin:/c/rust-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin:/c/rust-dlltool:$PATH"
   export CARGO_TARGET_DIR="C:/tessera-target"   # 可选：工作区路径含空格，放 ASCII 路径更稳
   unset RUSTFLAGS RUSTUP_TOOLCHAIN
   ```

</details>

### 4. 发布门禁

```bash
bash scripts/release-check.sh    # 作者 Windows GNU 环境的一键离线校验
```

依次运行 workspace 测试、`tessera-eval`、CLI 构建与冒烟（含 `ab --provider mock` 断言）、前端 `node --test`、host 测试（`scripts/test-host.sh`），输出 `RELEASE CHECK PASSED`。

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
apps/desktop/           Tauri 2 桌面端（frontend-src / dist / src-tauri / scripts / tests）
fixtures/               Rust / Python / C++ 样例项目
scripts/                release-check.sh、安装包签名脚本、弱模型工具调用代理
AB-REPORT*.md           真实模型 / 弱模型 A/B 实测报告
RELEASE.md              发布说明、配置速查、验证清单、已知限制、故障排查
```

## 验证与实测

- 最近一次全量验证（第十七~二十轮）：Rust workspace **395** 用例（core 90 / tools 64 / cli 36 / llm 21）、`tessera-eval` **21/21**、前端 `node --test` **65/65**、host **23/23**、`scripts/release-check.sh` 通过（`RELEASE CHECK PASSED`，CLI 冒烟含 `sessions export`）。
- 真实环境实测：DeepSeek `deepseek-flash` A/B（14 任务，含配对 McNemar / bootstrap 统计）；真实 LSP（rust-analyzer / pyright）；WSL2 Ubuntu 24.04 的 bwrap / Landlock 与 lldb-dap；Windows 真实 debugpy 调试与 PowerShell / cmd 终端；NSIS 安装包静默安装、启动、卸载冒烟。
- 如实结论：DeepSeek 上 baseline 与 tessera 在 14 任务中均为 42/42（天花板效应），`--full-guard` 下 harness 有额外 token / 步数 / 耗时成本；无 approver 的 guard-off 轮次因 Ask fail-closed 反而更低；真实弱模型（Qwen2.5-Coder-3B）小样本差异不显著（Fisher p≈0.53）——不宣称通用成功率提升。详见 `AB-REPORT*.md` 与 [RELEASE.md](RELEASE.md)。

## 已知限制

- Windows 安装包**未签名**（无证书）；`scripts/sign-installer.ps1` 提供签名 + 校验流程（已用自签证书验证管线）。
- 桌面终端面板**不是 PTY**（无 ANSI 全屏程序、Ctrl+C、resize），且仅 Windows host；PowerShell / cmd 行式管道。
- 窄屏（< 860px）下左右面板以浮层抽屉打开，聊天与输入框保持全宽；该布局在浏览器 mock 435×900 实测，桌面安装版最小窗口宽度为 1000px。
- 确定性自动验证默认开启；LLM verifier 默认关闭（配置 `verifier_model` 或 `verifier_enabled=true` 才启用）。
- 桌面前端用 esbuild 打包（无 HMR / dev server）；改前端后需 `npm run build` 并重新构建 host。
- 沙箱：Windows lowbox 只限制写入且默认关闭（opt-in）；macOS Seatbelt 仅单测、未真机验证；Linux bwrap / Landlock 在 WSL 验证；hooks 与桌面终端不走沙箱。
- MCP OAuth 的机密客户端 / 公网 HTTPS IdP / 真实浏览器拉起未实测；stdio 子进程仅做环境变量白名单，不是文件系统隔离。
- 调试面板变量只展开一层；未做列断点 / hitCondition / logpoint / 监视表达式持久化；多会话为 host 内存态。
- 主题：4 套内置配色（默认 / 米黄 / 豆沙绿 / 纯黑）；豆沙绿为绿阶调色（画布 `#C7EDCC`），纯黑为深色主题；原生窗口标题栏在 Windows 11 上随主题着色（DWM caption/text/border 颜色），Windows 10 上 DWM 颜色属性不生效、仅纯黑切换深色标题栏（浅色底）；主题仅保存在本机 localStorage。
- 模型与 API：服务商档案保存在本机 `providers.json`（明文 JSON，仅当前 Windows 用户可读，未做系统凭据加密）；API Key 不经 IPC 回传前端，也无法在编辑时回显（编辑留空即保留原 Key，复制按钮只复制本次输入内容）；「获取模型列表」依赖端点提供 `/models` 或 `/v1/models` 且接受该 Key；服务商档案只在输入框模型按钮中选中后生效；Anthropic 的 `Authorization: Bearer` 认证通过环境变量 `TESSERA_ANTHROPIC_AUTH=bearer` 传给 sidecar。
- 模型自管上下文 `context` 工具只编辑模型可见的消息范围（系统提示不可改；当前回合受保护；每步最多一次编辑；节省 tokens 为估算；被删消息仍留在事件日志中，仅通过 `context/snapshot` 改变后续投影）；桌面模型选择器的参考价为手工维护的 CNY 参考值（未知模型不显示价格）；「应用到此会话」以同一会话 id 重启 sidecar 恢复（历史保留，旧进程内后台 job / 调试会话不保留，运行中的回合会拒绝切换）；`sessions export` 为静态页面（不含子代理子日志）。
- 更多限制逐条列于 [RELEASE.md](RELEASE.md) §6，桌面端细节见 [apps/desktop/README.md](apps/desktop/README.md)。

## 文档

- [RELEASE.md](RELEASE.md) — 快速上手、配置速查、A/B 实测结果、RC 检查表、打包 / 签名 / 校验、已知限制、故障排查
- [apps/desktop/README.md](apps/desktop/README.md) — 桌面端架构、Host 命令、UI 验证记录
- [AB-REPORT.md](AB-REPORT.md)、[AB-REPORT-r10.md](AB-REPORT-r10.md)、[AB-REPORT-weak.md](AB-REPORT-weak.md) 等 — 真实模型 / 弱模型 A/B 实测报告

## 许可证

MIT（见 `Cargo.toml`）。
