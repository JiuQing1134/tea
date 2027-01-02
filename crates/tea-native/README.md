# tea-native — 纯 Rust 原生桌面 IDE

Tea 的桌面端，**全部用 Rust 编写**：`eframe / egui` + `glow`（OpenGL）原生渲染，没有 WebView、HTML、CSS、JavaScript、TypeScript 或 React。
应用本体是一个 Rust 二进制，通过 JSONL RPC 驱动 `te rpc` sidecar（与 CLI / TUI 共用同一内核）。

> **UI 布局总览以 [README.md](../../README.md) 的「桌面端 IDE」一节为准（单一来源）**；本文件只记录 crate 结构、跨平台窗口行为、构建测试与实测数据，避免重复维护 UI 描述。

## 模块

| 文件 | 作用 |
|---|---|
| `src/main.rs` | 入口：窗口选项（自绘标题栏 / macOS 原生红绿灯）、初始尺寸与位置（工作区居中）、应用图标、`eframe::App` |
| `src/app.rs` | 应用状态与动作：会话启动、RPC 请求 / 响应、工作区、文件、标题栏统一搜索（四路并发 + 分层排序）、服务商档案、审批、任务编排、Debug 动作；`LeftView` / `Menu` / `Dialog` / `SettingsPage` 枚举 |
| `src/state.rs` | 聊天状态机（RPC 记录 / 会话事件 → 时间线条目，含用量 / 子代理 tokens / `read_only` / 回答耗时）；单元测试 |
| `src/theme.rs` | 4 套配色（默认 / 米黄 / 豆沙绿 `#C7EDCC` / 纯黑）、绿色系品牌令牌、语法高亮色 `syn_*`、egui `Visuals`、圆角、间距 |
| `src/i18n.rs` + `i18n/*.json` | 7 种语言（`zh.json` 为源字典，另含 ja / ko / ru / fr / de，键集一致；`remediation.json` 为逐语言覆盖/新增词条层）；首次启动跟随系统语言（Windows `GetUserDefaultUILanguage`，其它平台 `LANG`） |
| `src/icons.rs` | 用 egui `Painter` 直接绘制的矢量图标（`Skills` 学士帽、`Plugins`、`Files`、`GitBranch`、`Items`、`Memory`、`Settings`、`Search`）与**无框手写体 "Tea" 品牌艺术字**（`brand_wordmark` / `brand_wordmark_size`：按墨迹包围盒实测并居中，无底色块、无描边，不溢出预留区域） |
| `src/fonts.rs` | 启动时探测系统字体（CJK / 韩文 / 等宽 / 手写体品牌字族），不内嵌字体文件 |
| `src/folder_picker.rs` | 系统文件夹选择对话框：Windows `IFileOpenDialog`（raw-dylib FFI）、macOS `osascript`、Linux `zenity`→`kdialog` 回退；外部程序只接收 argv，不经过 shell |
| `src/platform.rs` | 初始窗口放置（Windows 工作区 `SPI_GETWORKAREA` + DPI；其它平台回退）、Windows 11 圆角偏好（DWM corner preference）、Windows 系统 UI 语言 |
| `src/rpc.rs` | sidecar 进程管理（stdin / stdout / stderr 线程 + `UiMsg` 通道）、后台 CLI 调用 |
| `src/diff.rs` | 统一 diff → 结构化 JSON（Changes 视图）；`side_by_side(before, after)` 行级双边对齐（LCS + 大输入线性回退）与 `side_stats` |
| `src/ui/changes.rs` | AI 改动双边对比标签页：Before / After 两栏（行号、+N/-M、增删着色、4000 行上限）、确认修改（`change_accept`）/ 撤销修改（`change_revert`）按钮、Accepted / Reverted 状态；同一文件的多次编辑显示为一项，撤销回到 AI 第一次改它之前；命令改过的文件也列出，只能确认，不能撤销 |
| `src/ui/revert_confirm.rs` | 撤销会连带撤掉别的改动时（非 AI 改动、编辑器未保存文字）先弹出确认 |
| `src/debug.rs` | 进程内 DAP 引擎：独立工作线程（tokio + `tea-dap`）持有 `DebugRegistry`（多会话、条件断点、实时断点同步、监视表达式），UI 读 JSON 快照；含 `tea-fake-dap` 端到端测试 |
| `src/pricing.rs` | 模型参考价（CNY / 1M tokens）、上下文窗口、token / 耗时 / 费用格式化；单元测试 |
| `src/reasoning.rs` | 推理强度挡位：只读发现本机 Codex 模型目录（`model_catalog_json` / `commandcode-models.json` / `models_cache.json` / `models.json`，mtime+size 失效缓存）读取每模型 `supported_reasoning_levels`；未知模型回退 `minimal/low/medium/high/xhigh/max/ultra/ultrahigh`；`effort_choices` / `effort_label`；单元测试 |
| `src/images.rs` | 剪贴板图片读取与 PNG 编解码：`PasteSignals` / `PasteTracker` 粘贴和弦状态机；Windows 直读注册 PNG / CF_DIBV5 / CF_DIB（纯函数 `decode_dib_to_rgba`，arboard 兜底）；附件保存、缩略图纹理；单元测试 |
| `src/syntax.rs` | 轻量词法语法高亮（Rust / Python / JS / TS / C / C++ / JSON / Markdown）；单元测试 |
| `src/settings.rs` | `<配置目录>/native-ui.json`（原子私有写）与编辑器恢复草稿（按 workspace+path 哈希、Unix 0600） |
| `src/ui/mod.rs` | 根布局（`main-window` 全屏 `Order::Middle` Area + 可重排浮窗；常驻活动栏 + 可折叠侧边栏 / 聊天与编辑器主列，窄窗抽屉；独立 Debug 窗口；设置浮层与小对话框）、快捷键（含 Ctrl+P 聚焦标题栏搜索、Ctrl+, 设置、Ctrl+反引号 打开外部终端、F5 / Shift+F5 / F10 / F11 / Shift+F11）、搜索防抖与点击外部关闭下拉、28px 控件基线、面板拖拽调宽、`edge_resize_dir` 仅左/右/下 5px 缩放（顶部留给标题栏 StartDrag） |
| `src/ui/titlebar.rs` | 自绘标题栏：无框手写体 Tea 品牌艺术字（20pt 墨迹高，约 59pt 宽）、`File / Edit / Run / Help` 菜单与窄窗 `…` 溢出、内嵌全局搜索框、主侧栏开关、窗口控制按钮、拖拽 / 双击最大化；自绘按钮发布 AccessKit 名称 |
| `src/ui/menu.rs` | 标题栏菜单动作：新建对话/工作区、设置、编辑、构建/运行/测试、外部终端、Debug 窗口、Problems、Events & Output；按上下文禁用不可执行动作 |
| `src/ui/title_search.rs` | 标题栏搜索结果下拉；`Ctrl+P` 仅文件、`Ctrl+Shift+O` 仅符号、`Ctrl+Shift+F` 仅内容，按钮进入 All；键盘导航、打开与空态 |
| `src/ui/sidebar.rs` | 左侧 **活动栏**（46px 常驻竖条：默认 Skills / Plugins / Files / Source Control / Items / Memory / Chats / Agents / Team 九项，**可拖动图标排序、右键隐藏、底部滑杆按钮打开「自定义侧边栏图标」对话框（显示/隐藏勾选、↑↓ 排序、恢复默认，最后一个可见图标不可隐藏）**；底部设置齿轮；当前视图高亮；点击当前图标折叠侧边栏）+ **侧边栏**（当前视图、Source Control diff、Items/Tasks、`.tea/MEMORY.md` 与底部对话历史 / `+` 新建对话） |
| `src/ui/debug.rs` | 独立 Debug（DAP）窗口：Program / Args / Adapter、启动 / 停止、传输控制、断点（条件编辑 / 添加 / 删除）、调用栈、Variables、Evaluate、Watch；输入框与按钮统一为 28px 高 |
| `src/ui/chat.rs` | 顶栏、时间线、Markdown 助手回复（推理折叠在气泡内）、工具卡、回答用量脚注、Composer（左对齐输入、Enter 直接发送、权限/工作区/模型 chip、队列条、可拖拽输入区边界、按模型挡位的推理强度下拉、PasteTracker 图片粘贴）与底边弹层 |
| `src/ui/markdown.rs` | 无 HTML/JS 执行的助手 Markdown：标题、段落、列表、引用、表格、行内代码、横向滚动且语法高亮的 fenced code；解析与安全文本单测 |
| `src/ui/working.rs` | 工作中指示器：紧凑三点脉冲（3 个 2.5 px 圆点、间距 6.8 px、约 18.6×14 px、亮度波左→右、~30 fps 自请求重绘、无障碍名 `Working…`）+ 12 条趣味状态短语（`PHRASES`，每 5 秒轮换，FNV-1a 偏移按 Agent / 会话错开，`busy_elapsed` 锚定每段忙碌起点，7 种语言齐全）；用于 Agents 时间线忙碌行、Chats 忙碌行以及「只有推理、尚无正文」的流式助手气泡（Reasoning 标题下方） |
| `src/ui/editor.rs` | 文本编辑器（行号、语法高亮、断点 gutter 点击切换、跳转 / 保存）与 Office 结构预览（docx / pptx / xlsx） |
| `src/ui/settings.rs` | 设置中心 8 页（外观与语言 / 模型与 API / 提示词 / Skills / Plugins / Agent & session / Workspace trust / Host, balance & session）及可复用的安全区（taint 清除、持久授权撤销与两步清空）；卡片折叠持久化 |
| `src/ui/overlays.rs` | Toast（Tooltip）、审批模态框（每帧置顶 fail-closed）、全部浮窗（`Order::Middle`，与主界面同层点击置前，`raise_window` / `window_is_front`；拖动条覆盖卡片顶部 20px 内边距）：会话菜单、Fork/Rewind、Item/Prompt 编辑、Task Diff/Steer、未保存关闭确认，以及新会话设置 / 工作区信任与安全区 / Host / Problems / Events & Output 小对话框 |
| `src/ui_tests/` | 无头 UI 测试目录模块（`mod.rs` + 11 个功能子模块，实际数量以测试输出为准）：自绘控件、菜单与搜索/快捷键、窄窗抽屉、设置 8 页与安全区、编辑器保存/冲突/草稿恢复、Composer（入队 / Esc / 推理 / 权限 / 拖拽调整大小）、模型与独立调试窗口、窗口层叠与顶边拖动（`ViewportCommand` 捕获）、按模型推理挡位 |
| `build.rs` + `tea.rc` | Windows 下用 `windres` 把 `icons/icon.ico` 编译为 exe 资源（图标）；找不到 windres 时跳过并警告 |

## 跨平台与窗口行为

- **自绘标题栏**：Windows / Linux 为无边框窗口，标题栏与窗口控制按钮由 egui 绘制；移动 / 最大化通过 `ViewportCommand::StartDrag` / `Maximized`，缩放通过边缘 `BeginResize`。**不使用任何 OS 原生标题栏着色 API**（Windows DWM caption 着色等）；macOS 保留系统红绿灯。
- **窗口放置**：Windows 下用 `SystemParametersInfoW(SPI_GETWORKAREA)` 取工作区（不含任务栏），按 DPI 换算后取 86% 尺寸并居中；其它平台回退到 eframe 居中。窗口不置顶、不改变 Z 序、不锁定鼠标。
- **启动不闪黑框**：eframe 先以隐藏窗口创建并渲染首帧，再显示窗口。
- **圆角**：Windows 11 通过 `DwmSetWindowAttribute(DWMWA_WINDOW_CORNER_PREFERENCE, ROUND)` 请求系统圆角；macOS 用系统装饰窗口；Windows 10 / 其它 Linux 窗口管理器下为直角。
- **图标**：`icons/icon.ico`（exe 资源，**10 帧：256/128/96/64/48/40/32/24/20/16** —— 256 为 PNG，其余为经典 32 位 BMP/DIB 帧 + 全不透明 AND mask，经典 GDI+ 也能读取；每帧从 1024px 矢量母版按面积精确降采样，16–24px 用更大的字宽比例）、`icons/icon-128.png`（窗口 / 任务栏）、`icons/icon.png`（256px）为**全幅不透明正方形**薄荷绿渐变瓦片（顶 `#C2E9CF` → 底 `#86CEA1`，alpha 全 255、无边框环、无透明角）＋手写体 "Tea"（按墨迹包围盒居中、留在瓦片内）。顶部渐变刻意不接近白色，避免在 Windows 11 浅色/绿色主题开始菜单上「融化」成白边。由 `cargo xtask make-icon` 生成。**界面内品牌字**不是图片：`icons::brand_wordmark` 用同一系统脚本字体（Segoe Script Bold 等）实时绘制**无框艺术字**（标题栏 20pt 墨迹高、欢迎页 60pt 墨迹高，颜色用主题 `brand_ink`），无底色块与描边，按墨迹包围盒适配居中，修复了旧 `brand_tile` 因 egui FontId=em 与 ab_glyph PxScale=行高口径不一致导致 "Tea" 超框、整体像长方形的问题。**安装器插画**（`cargo xtask make-installer-art`）头部条与欢迎侧栏同样改画无框手写 Tea 艺术字。

## 构建与测试

```bash
cargo build --release -p tea-native     # 产物在 target/release/tea-native.exe（本机按规则 C12 在 E 盘编译、复制到 D 盘）；当前产物约 41 MiB（42,837,504 B；SHA-256 见 release/SHA256SUMS.txt）
cargo test -p tea-native                # 运行全部用例（实际数量以测试输出为准；cargo xtask release-check 汇总）
cargo xtask make-icon                       # 重新生成绿色 "Tea" 艺术字图标（icons/*.png + icon.ico）
cargo xtask release-check                   # 全量门禁（含本 crate 测试）
```

`Cargo.toml` 开启 eframe AccessKit feature；release profile 开启 `opt-level=3`、`codegen-units=1`、`strip=true`。Windows 下 `build.rs` 用 `windres` 编译 `icons/icon.ico`，找不到时仍可构建但无非图标资源。

**Windows GNU 工具链注意事项**：本仓库的 `.cargo/config.toml` 不含机器相关路径——需要 `--sysroot` / `-L C:/rust-dlltool/winapi-libs` / 自定义 `CC_*` 的机器请把这些写进用户级 `$CARGO_HOME/config.toml`（见主 README「构建 → 环境要求」）。egui/winit 依赖的 `windows-sys` 0.52/0.48 import 库（`libwindows.0.52.0.a` / `libwindows.0.48.5.a`）需放在 ASCII 路径（如 `C:/rust-dlltool/winapi-libs`），否则 GNU ld 无法从含中文的用户目录读取。

## 测试覆盖

- 单元测试：主题、状态机、i18n（6 份词典键集合与 zh 完全一致、无空译文）、diff、pricing、语法高亮、平台语言映射、DAP 引擎（`tea-fake-dap` 端到端：启动 → 断点 → 帧 / Locals / Watch → Evaluate → 单步 → 带条件断点实时同步 → 终止）。
- 无头 UI 测试用合成的 egui 事件覆盖菜单、范围搜索与 Esc 优先级、活动栏六项视图、侧边栏与历史、设置及安全区、编辑器保存/冲突/恢复、Composer、独立 Debug 窗口、Items/Activity 对话框和最小宽度抽屉；测试不移动系统鼠标，也不抢系统焦点。
- 搜索排序单元测试（`app.rs`）：文件命中按 名称精确 > 词干前缀 > 名称包含 > 模糊 排序；符号命中按分层与名称长度排序。

## 实测（2026-12-27 历史构建实测：25.4 MB 旧版，Windows 11 / 1920×1080 @125%，release 构建）

> **当前构建实测（2026-12-31，release `tea-native.exe` 42,980,864 B，Windows 11 / 1920×1080 @125%，3 次）**：启动到窗口可见中位 **136 ms**（83–419 ms）；`TEA_PERF=1` 启动分段：fonts 12.1–13.0 ms、app_built 712–1,298 ms、first_draw 719–1,305 ms、first_frame 5.7–7.9 ms、空闲帧均值 1.3–1.8 ms；空闲工作集 **179.7 MB**（暖机；冷首轮 238.3 MB）/ 私有内存 **244.2 MB**（中位；冷首轮 294.7 MB）/ 28 线程。方法见 [docs/perf/README.md](../../docs/perf/README.md)。
>
> **历史数据说明**：下表是 **2026-12-27** 对当时 25.4 MB 旧构建的实测（~536 ms / 189.7 MB / 244.2 MB），仅作历史对照，不再代表当前构建；当前产物大小与 SHA-256 见上文与 [release/SHA256SUMS.txt](../../release/SHA256SUMS.txt)。

| 指标 | tea-native（2026-12-27 旧构建） | 旧版 Tauri（对照，同为 release） |
|---|---|---|
| 启动到窗口可见 | ~536 ms | ~1801 ms |
| 空闲工作集 | 189.7 MB（1 个进程，22 线程） | 392.5 MB（主进程 + 6 个 WebView2 进程） |
| 私有内存 | 244.2 MB | 251 MB |
| 可执行文件 | 25.4 MB | 38.1 MB（另需 WebView2 运行时） |
| 窗口矩形 | 135,71–1786,949（底边高于任务栏） | 125,26–1794,1002 |

## 第三十三轮（2026-12-28）：生态仓库接入 + 对话框粘贴图片

- **Sources 对话框**（`src/ui/sources.rs`）：Skills / Plugins 面板顶部「Repositories」按钮打开 `Dialog::Sources`：接入 Claude Code / Codex / DeepSeek 技能与插件仓库（官方预设一键接入、自定义 URL / `owner/repo` / 本地文件夹、已接入列表刷新 / 移除、Working… 与错误提示）；列表卡片显示生态徽标（`eco_label`: Claude Code / Codex / DeepSeek / Generic）；外部已安装技能只读（`managed:false` 不显示 Remove）。
- **图片附件**（`src/images.rs` + `ui/chat.rs` + `app.rs`）：`arboard` + `image`（png）依赖；输入框 Ctrl+V 读剪贴板图片（PNG 存 `.tea/attachments/`）、拖放图片文件、48px 缩略图条（✕ 移除并删文件）、可空文本只发图、`QueuedPrompt{text,images}` 队列与重试保留、用户气泡缩略图（纹理按路径缓存）、`Item::User.images` 从 `turn/started.images` 解析；每条消息最多 9 张、合计不超过 40 MiB；支持 PNG/JPEG/GIF/WebP 并按内容校验，上传前把超限图片缩放/压缩（base64 ≤5 MiB、长边 ≤8000 px）。
- **i18n**：remediation overlay 各语言 77 → 99 键。
- **测试**：native 41 passed（images 2 + 无头流程追加图片与 Sources 两段）。

## 第三十四轮（2026-12-28）：浮窗可拖动/非模态 + 固定搜索栏 + 仓库批量接入

- **非模态可拖动浮窗**（`src/ui/overlays.rs`、`ui/settings.rs`、`ui/mod.rs`、`app.rs`）：移除 `backdrop()` 全屏遮罩与点击外部关闭；`Dialog::*`（会话默认/信任/Host/Problems/Events/Sources）、设置面板、Fork/Rewind、Task diff/Steer、Item 编辑器、技能/插件详情、提示词编辑器、未保存确认全部改为拖动标题行（`window_header` / `drag_region` + `float_pos` / `commit_window`，按窗口 id 记忆在 `NativeApp::floating_positions`，钳制回屏幕）并可点击穿透操作下方主界面；审批门禁仍保留 fail-closed 遮罩但也可拖动。补齐 × 关闭按钮；Esc 链新增提示词编辑器与技能/插件详情；快捷键 `modal_open` 仅在审批/未保存确认时挂起。`NativeApp::window_rects` 记录每帧浮窗矩形供无头测试命中。
- **Skills/Plugins 固定工具栏**（`ui/sidebar.rs`）：顶部「仓库」行 + 搜索框固定在面板上方，结果列表在内部 `ScrollArea` 滚动（id_salt 含 query，搜索词变化回到顶部）；设置页内嵌使用 `draw_skills_embedded` / `draw_plugins_embedded`。无头测试用滚轮滚动列表后断言搜索框矩形不变且仍可点击输入。
- **仓库批量接入 UI**（`ui/sources.rs`、`app.rs`、`rpc.rs`）：多行输入（`parse_targets` 按行去重）+「接入 {n}」；预设多选（选择/已选、全选/取消选择、接入已选 ({n})、逐项接入、连接中… 徽标）；后台并发 `add_sources` 经 `CliResult::SourcesProgress`（Started/Finished 更新 `in_flight` 与逐项错误）/ `SourcesBatchDone`（汇总 toast、重载 sources/skills/plugins）回报进度；`sources.action_rects` 记录按钮矩形供无头测试点击 `Select all` → `Connect selected` 完成本地双仓批量接入。
- **速度**：GitHub API 单次取 size + default_branch；压缩包先试默认分支；稀疏下载 24 并发；`catalog()` 扫描缓存（增删刷新失效）。实测 4 个官方预设并行批量接入 17.7 s（逐个串行约 44–48 s）；单仓 claude-skills 9.8 s、codex-skills 3.7 s、deepseek-harness 5.9 s（原 19.7 s）。
- **i18n**：remediation overlay 各语言 99 → 110 键（11 个新增批量/多行输入键）。
- **测试**：native 41 passed（无头流程新增拖拽/非模态/输入、固定搜索滚轮、批量点击与进度事件断言）；workspace 602 passed。

## 第三十五轮（2026-12-28）：窗口层叠/顶部拖动 + 推理强度挡位 + 粘贴图片 + 完全访问 + 更名 Tea

- **窗口层叠与顶边拖动**（`b9389cc` + 本轮补齐）：主界面改为全屏 `Order::Middle` Area `"main-window"`，与设置/全部浮窗同层按点击置前；审批遮罩+卡片始终最上；菜单 Foreground、toast Tooltip；所有入口 `raise_window`；浮窗拖动条覆盖卡片顶部 20px 内边距（`window_header` / 设置标题区 / 审批头部）。主窗口 `window_edges()` 顶部 5px 不再做 `BeginResize(North)`（winit 0.30 无边框窗口无 NCHITTEST 边框），新增 `edge_resize_dir()` 仅左/右/下 5px 缩放，顶部整条留给 `StartDrag`/双击最大化；无头测试断言 y=2 拖出 `StartDrag` 且无 North resize、左边缘/左上角仍 `BeginResize(West)`。
- **推理强度按模型挡位**（`src/reasoning.rs`、`ui/chat.rs`、`ui/settings.rs`、`settings.rs`、`app.rs`、`i18n`）：从本机 Codex 模型目录读取每模型 `supported_reasoning_levels`（`config.toml` 的 `model_catalog_json`、`commandcode-models.json`、`models_cache.json`、`models.json`，mtime+size 失效缓存），模型弹层与设置共用；未知模型回退 Default/Off + `minimal/low/medium/high/xhigh/max/ultra/ultrahigh`；`UiSettings::sanitized` / `set_reasoning_effort` 使用 `tea_config::normalize_reasoning_effort`；i18n remediation +5 键×6 语言（各 115）。
- **粘贴图片**（`src/images.rs`、`ui/chat.rs`、`ui/menu.rs`、`Cargo.toml`）：修复 egui-winit 在 press 阶段吞掉 Ctrl/Cmd+V 导致的粘贴永不触发；`PasteSignals` + `PasteTracker` 处理 `Event::Paste`、release 回退、Ctrl 先松（1s 和弦锁存）、长按 auto-repeat 只附一次、按 Ctrl 连按 V 每次触发、普通输入 `v` 不误触；Windows `clipboard-win` 直读注册 PNG / CF_DIBV5 / CF_DIB（DIB 解码 24/32bpp、BI_RGB/BI_BITFIELDS、top-down/bottom-up、V5 BI_RGB alpha 掩码且全 0 回退不透明），arboard 兜底；Edit→Paste 输入框聚焦时先尝试附图片。
- **完全访问 / 工具层**（`tea-policy`、`tea-core`、`tea-tools`、`tea-orchestrator`）：FullAccess 下不产生内置 Ask 且无工作区包含限制（保留 Critical/Privileged Deny 与显式配置规则）；工具层 `ToolCtx::workspace_contained` 每步按实时策略设置；worktree 任务读取共享 policy 的实时 `active_mode()`/`rules()`。
- **更名 Tea**：crate/包 `tea-*`、桌面端二进制 `tea-native`、CLI 命令 **`te`**（sidecar 查找 `te.exe`/`te-<triple>`，`TEA_BIN`）、数据目录 `.tea` 与 `%APPDATA%\tea`、环境变量 `TEA_*`、app id `dev.tea.desktop`、i18n 文案、安装器与产物（`Tea_0.1.0_x64-setup.exe`、`te-x86_64-pc-windows-gnu.exe`、`tea-native-x86_64-pc-windows-gnu.exe`、`tea.ico`）；项目目录 `D:\My agent\tea`。
- **测试**：native **61 passed**（images/reasoning/settings/ui_tests 新增覆盖）；workspace **633 passed**；eval 22/22；`cargo xtask release-check` PASSED。

## 已知限制

- 编辑器是轻量词法语法高亮（无 LSP 补全 / 跳转）；Debug 面板变量只展开一层，界面只编辑 `condition`（`hitCondition` / `logMessage` 在 `debug` 工具与 `te debug --break` 中可用）。
- 不含内嵌终端；`Run → Open external terminal` 会启动系统终端，不再占用主界面空间。
- 标题栏搜索只有下拉结果（分组上限 文件 8 / 符号 5 / 内容 5 / 会话 3），没有独立的结果分页；Quick Open 已并入该搜索框。
- 左侧活动栏放 9 个视图（Skills / Plugins / Files / Source Control / Items / Memory / Chats / Agents / Team，可拖拽排序与隐藏；Team 可选为 Agents 内 Tab），设置齿轮固定在活动栏底部；设置中心包含外观与语言、模型与 API、提示词、Skills、Plugins、MCP services、Computer Use、Agents、Agent & session、Workspace trust、Usage & runtime、Agent Trace、About 共 13 页（新会话设置 / 信任 / Host 的小对话框仍可从菜单快捷打开）。
- 聊天队列与自动续跑在桌面客户端侧实现（sidecar 的 `prompt` 仍一次只接受一个回合）；手动压缩在运行中会延迟到回合结束执行。若 sidecar 在 `turn/ended` 之后仍在收尾（turn-end hooks），紧随其后的 prompt/compact 可能收到 `turn already running`：客户端把消息放回队首并在 300ms 后自动重试。推理强度按模型挡位提供（Default/Off + 本机 Codex 目录该模型的 `supported_reasoning_levels`，未知模型回退 minimal/low/medium/high/xhigh/max/ultra/ultrahigh 及自定义安全 token），映射为 Anthropic `thinking.budget_tokens`（high 及以上预留 4096 输出余量；未知自定义走 high 档）/ OpenAI-compatible `reasoning_effort`（`off`/`none` 分别为 disabled / `"none"`），其实际效果取决于上游模型/中转是否支持。
- 侧边栏内容区使用 solid 滚动条（占 10px 槽，静止时几乎不可见）；窄窗口使用抽屉，避免压缩聊天与编辑区。
- Linux / macOS 未经真机验证（字体回退、圆角与交通灯布局仅按平台分支实现）。
- 恢复草稿只覆盖手动编辑器内容；截断文件与 Office 只读预览不会写入草稿。清理 taint 只在没有活动回合时允许。

## 第四十二轮（2026-12-29）：多 Agent 控制面（Agents 视图 + 51 Agent / 59 Provider 图标目录）

- 活动栏新增第 8 项 **Agents**（`Icon::Agents` 三节点图标，追加在末尾，原 0–6 索引/坐标不变）；`LeftView::Agents` 持久 key `agents`。
- `src/agents.rs`：`AgentsBridge` 后台工作线程（`tea_agents::Hub` + 现有 `UiMsg::Agents` 通道，`ctx.request_repaint()`）；`AgentsState`（列表、时间线、草稿、审批、指令表单、图标纹理缓存、测试用 rect 记录）；`brand_texture`（`image` 解码内嵌 PNG → egui 纹理）与 `paint_brand_tile`；测试/`TEA_AGENTS_DISABLE=1` 使用 detached bridge 并记录 `agent_cmd_log`。
- `src/ui/agents.rs`：侧栏列表（New agent、筛选、warnings、会话卡片：品牌图标/状态点/标题/类型/工作区/摘要/时间）；主列详情（头部、提示横幅、审批卡片、Markdown/推理折叠/工具卡时间线、Guide to completion 面板、Composer + Send/Steer now、Stop）；New agent 表单（Claude Code / Codex / ACP agent，ACP 下拉带图标）。Agent 视图的选中、草稿、输入框与现有 Chat/后台 sidecar 状态完全隔离；打开文件/切换会话/新建对话会退出详情。
- `src/ui/catalog.rs`：Settings → **Agents** 页（51 个 Agent 图标瓦片、安装/配置检测、ACP 徽标、搜索、配置路径提示）；Models & API → **Provider library**（59 个服务商，图标/名称/官网/分组/协议徽标/base URL/搜索，点击预填 `ProfileDraft` 并进入现有编辑器）。
- `ui/settings.rs`：`SettingsPage::Agents` 标题/副标题/导航第 9 项；`section` 改为 `pub(crate)` 供 Provider library 复用；Providers 页在 quick setup 后插入 Provider library。
- `ui/sidebar.rs` / `ui/mod.rs` / `icons.rs`：第 8 个活动栏图标、Agents 全高侧栏视图、主列详情接管、`draw_main` 提前分支；i18n `remediation.json` 6 语言各 241 键（+81）。
- 测试：`agents_view_lists_agents_detail_and_new_form_keep_chat_state_isolated`（列表/详情/发送/Steer/Stop/Back/New agent/ACP 表单 + Chat 草稿与队列不受影响）、`settings_agents_catalog_and_provider_library_render_embedded_brand_icons`（Agent/Provider 图标纹理解码）；native 共 140 测试全过。

## 第四十三轮（2026-12-29）：冲突暂停 UI（配合 worktree 隔离 / 文件锁 / CI 合并）

- `src/agents.rs`：`AgentsState.conflicts`（来自 `HubSnapshot.conflicts`）、`resume_rect`、`NativeApp::resume_selected_agent`（发送 `HubCommand::ResumeAgent`）。
- `src/ui/agents.rs`：侧栏会话元信息在 `AgentSummary.paused` 时追加 `Paused`；详情顶部冲突横幅显示 `conflict_note` 与 `Resume` 按钮；`Action::ResumeAgent`。复用现有 i18n 键 `Paused` / `Resume`。
- 后端（`tea-agents`）：git 仓库中 New agent 默认自动创建独立 worktree；共享工作区同文件冲突会暂停后写者并显示横幅；worktree 合并/清理由 `te agents diff/apply/merge/cleanup` 完成（桌面暂未加对应按钮）。无头 UI 测试保持通过。

## 第四十五轮（2026-12-29）：工作中指示器 — 三点脉冲 + 趣味轮换短语

- **新模块 `src/ui/working.rs`**：用紧凑的三点脉冲替代原来 28 px 的 `egui::Spinner` 大圆弧——3 个半径 2.5 px 的圆点（中心间距 6.8 px，槽位约 18.6×14 px），亮度用锐化余弦脉冲（`PULSE_SECS = 1.25 s`，`PULSE_STAGGER = 0.18`，`DIM_ALPHA = 0.38`，`PULSE_SHARPEN = 1.25`，α 0.38 → 1.0）描出**从左到右**移动的亮点，任意时刻最亮圆点 α ≥ 0.51（浅色主题也不会整组熄灭）；仅可见时自请求 ~30 fps 重绘：`request_repaint_after(1/30 s + predicted_dt)`（egui 从延迟里减去 `predicted_dt` ≈ 16.7 ms，加回后后端实际等待 ≈ 33 ms，比 Spinner 的逐帧重绘更省）；无障碍角色 `ProgressIndicator`、名称 `Working…`。
- **趣味状态短语**：`PHRASES` 12 条英文源键（如 `Cooking up something big…`、`Don't rush me — sprinting…`、`Running on caffeine…`），每 5 秒轮换（`phrase_index(time, offset)`）；Agents 行用 `offset_for(Agent key)`，Chats 行用 `offset_for(会话 id 或 "tea") ^ turn_seq`（FNV-1a 只哈希 key，回合号随后 XOR 进来）错开起始短语；`busy_elapsed(ctx, key, now)` / `reset_busy(ctx, key)` 用 egui temp data 把旋转锚定到每段忙碌的第一帧（第一条短语完整显示 5 秒，离开忙碌态即清理）。中文为「正在憋大招…」「别催，正在飞奔…」「正在和 bug 斗智斗勇…」「处理器有点烫…」「正在等灵光一闪…」等，另有 ja / ko / ru / fr / de 译文（法语用弯引号 ’），全部经 `t()` 走 i18n。
- **调用点**：
  - `ui/agents.rs`：时间线尾部的 `Working` 行（原 `ui.spinner()` + 静态「处理中…」）改为 `working::dots`（`pal.text_2`）+ 轮换短语（11.5 px `pal.muted`，按可用宽度截断，截断时悬停显示全文）；非忙碌时 `reset_busy`。
  - `ui/chat.rs`：`draw_timeline_tail` 的忙碌行改为同一三点（`pal.text_2`）+ 轮换短语，并保留 ` · 第 N 步`（`step {n}`）后缀——截断时为后缀预留宽度、只截短语（悬停显示全文），窄窗格不再挤掉步骤计数；`draw_assistant` 的 `else if streaming` 分支（流式中尚无正文时——正常可达的情况是只有推理在流式到达）在气泡内、推理折叠标题下方显示三点脉冲（原 `streaming && !has_reasoning` 分支几乎不可达）。
  - 其他 `ui.spinner()`（Agents 的 `Loading conversation…`、Debug 状态、设置页刷新/拉取 ×3、标题栏搜索）属通用加载态，保持不变；Sources 的 `Working… (n)` 本来就是文字徽标，不是 spinner。
- **i18n**：`i18n/remediation.json` 每个语言 +12 键（248 → 260）。
- **测试**：`working.rs` 单测 4 项（圆点脉冲范围与左→右峰值顺序、短语轮换与偏移、短语唯一且短、`busy_elapsed` 锚定与重置）、`i18n::tests::every_working_phrase_is_translated`（6 份词典覆盖全部短语键且译文不同于英文源键）、无头 UI 测试 `working_indicator_paints_three_pulsing_dots_left_to_right`（仅按半径 < 2.8 px 过滤出 3 个圆、t=0 左点最亮→中点→右点、预热后 repaint 延迟 25–40 ms）与 `working_indicator_paints_in_agents_timeline_and_chat_busy_row`（真实 `ui::draw`：Agents 详情空闲无圆点 / Working 在 detail 内 3 个间距 6.8 px 的圆点；Chats 忙碌行 +3 圆点；仅推理流式气泡在 Reasoning 标题下方 +3 圆点）；`cargo test -p tea-native` **148 passed**；`cargo clippy -p tea-native --all-targets --no-deps -- -D warnings` 通过；rustfmt 检查通过。


## 第四十八轮（2026-12-30）：活动栏图标自定义 — 拖拽排序 / 显示隐藏

- `src/settings.rs`：`UiSettings` 新增 `rail_order` / `rail_hidden`（`#[serde(default)]`，旧配置兼容）；加载时规范化（去重、丢未知 key、补齐 9 视图、至少保留一个可见图标；空 `rail_order` = 默认顺序）。
- `src/app.rs`：`LeftView::ALL` / `parse_key`、`normalize_rail_order` / `normalize_rail_hidden` / `rail_visible_views`、`RailMenuAction` / `RailMenu`、`Dialog::SidebarIcons`；`NativeApp::{rail_visible_views, rail_view_hidden, rail_can_hide, rail_customized, set_rail_hidden, move_rail_view, move_rail_order_entry, reset_rail_order}` 全部立即持久化；启动时被隐藏的 `left_view` 回退到首个可见视图。
- `src/ui/sidebar.rs`：`draw_rail` 图标改为 `Sense::click_and_drag()`：拖拽时浮起图标跟随指针 + 插入线，松开落位并保存；右键图标/空白处打开 rail 菜单；底部新增 `Icon::Sliders` 自定义按钮；`draw_icons_dialog`（9 行开关 + ↑/↓ + 恢复默认，Team 在 `agents_tab` 放置下有说明）。
- `src/ui/overlays.rs`：`draw_rail_menu`（Hide {name} / Reset sidebar icons / Customize sidebar icons，外部点击与 Esc 关闭）；`draw_dialog` 接入 `Dialog::SidebarIcons`；`src/ui/settings.rs` 外观页新增 Activity bar 入口卡片；`src/ui/mod.rs` Esc 关闭 rail 菜单。
- i18n `remediation.json` 6 语言各 +12 键；新增无头测试 `rail_customization_drag_reorder_hide_show_and_persist`（拖拽排序/右键隐藏/对话框开关与排序/重置/最后一项保护/持久化与规范化）。`cargo test -p tea-native` **172 passed**；`cargo clippy -p tea-native --all-targets --offline --no-deps -- -D warnings` 通过；`cargo fmt -p tea-native -- --check` 通过。


## 第四十九轮（2026-12-30）：PTC 模式（Programmatic Tool Calling）

- 新 crate `tea-ptc`（Boa 0.22 + oxc 0.164）；内核 `RunConfig.ptc` / `run_code` / `ptc/*` 事件；CLI `--ptc`、RPC `set_ptc_mode`、设置「智能体与会话 → PTC mode」；详见 `RELEASE.md` 第四十九轮。

## 第五十轮（2026-12-30）：改动双边对比 + 互通总线 + 订阅 UI + 可停靠聊天 + 命令面板 / 用量环 / 审批 Diff

- `src/ui/changes.rs`（新）+ `src/diff.rs::side_by_side`：Source Control 默认作用域「AI 改动」列出本会话 `file/changed`（未 accepted/reverted）的 AI 改动（工具标签 / 路径 / Pending），点击打开全宽 Diff 标签页（Before | After 两栏、行号、`+N/-M`、增删着色、4000 行上限）；「Confirm change」发 RPC `change_accept`，「Revert change」发 `change_revert`（撤销后重读 after 文本、重载打开的 FileBuf 并刷新 git 改动；撤销回到 AI 第一次改该文件之前，含非 AI 改动时 RPC 返回 `other_changes`，确认后带 `force: true` 重发）；pre-image 经 `artifact_read` 取回并缓存；`Pending::{ChangeAccept, ChangeRevert, ArtifactRead}`。
- 审批卡（`ui/overlays.rs` + `state.rs`）：`ApprovalRequest` 新增 `risk` / `diff`（解析 `approval_request` 记录的字段），显示风险药丸（low/medium/high/critical）与可着色滚动 Diff 预览；`rememberable=false` 或 `persistable=false` 时禁用对应的「本会话允许 / 总是允许」并说明原因；模态体可滚动以适配 1000×640。
- 聊天面板可拖动停靠（`app.rs` / `settings.rs` / `ui/mod.rs` / `ui/chat.rs`）：`ChatDock{Main, Sidebar, Float}`、`chat_dock` / `chat_float` / `chat_sidebar_ratio` 持久化；顶栏左侧 20px 把手拖动 → 3 个投放区（侧边栏 / 主区域 / 底部浮动条）高亮；侧边栏上下分区（6px 分隔缝，双击复位 0.5）；浮动窗口 `Order::Middle` 可移动 / 可缩放；右键盘「Dock chat to sidebar / main area / Float chat」。
- CLI 订阅（`tea_agents::subscription::detect_all` 后台线程 → `UiMsg::CliSubs`）：设置 → 模型与 API 新增「Local CLI subscriptions」卡片（Claude Code / Codex 版本与登录状态 + 「New session with …」→ Agents 新建表单预选 provider）；Agents 新建表单显示订阅提示。
- 命令面板（新 `src/ui/palette.rs`）：`Ctrl+Shift+P` 居中浮层（输入框 + 最多 10 行、↑↓ Enter Esc、点击外部关闭），27 条命令（9 视图、4 设置页、新建对话 / 对话框、切换侧边栏、循环主题、调试窗口、外部终端、压缩、聊天停靠）。
- 用量环（`ui/chat.rs::draw_ctx_popup`）：56px 环形图（输入 / 缓存读 / 缓存写 / 输出 + 总 token + 缓存命中率），在会话用量为 0 时隐藏。
- Agents 视图 bus 信息（`agents.rs` / `ui/agents.rs`）：`AgentMsg::BusPeers(Vec<BusPeerView>)` 经 `tea_bus::Bus` 同步；成员行显示当前操作 + 进度（行高 66→82），等待审批 / 提问状态覆盖状态文字；详情头部显示操作 + 进度 + 当前任务。
- 欢迎页本地日期时间（`time` crate `now_local`）。
- i18n `remediation.json` 6 语言各 475 键（键集一致）；无头测试 205 项。


## 第五十一轮（2026-12-30）：会话状态显式化（session_phase / ui_snapshot）+ 状态缺陷修复

- `app.rs`：`session_phase()`（starting / failed / exited / idle / waiting_approval / waiting_input / turn_pending / running / ready）与 `ui_snapshot()`（JSON：session_phase、connection、awaiting_turn_start、busy、queued_prompts、pending_*、start_error、sidebar_open、chat_dock、left_view、active_tab、dialog、settings_open、cmd_palette、search_open、agents_selected）——DX 测试与 AX 的单一状态快照。
- 修复：`send_prompt` 在 `rpc_request` 失败（无 RPC/写失败）时恢复输入并返回 false，不丢消息；`awaiting_turn_start` 增加 `awaiting_since` + 30 s 超时（pump 检查并 `request_repaint_after`，超时后提示并释放输入/队列），Esc 可取消等待中的启动；`approval_busy/approval_feedback` 在 Exit / spawn / promote 复位；启动失败分支清理 `pending_prompt/pending_dispatch`；`set_sidebar_open(false)` 且 `chat_dock == Sidebar` 时自动把聊天停靠回主区域（Ctrl+B 与标题栏开关均经此助手）。
- 测试：`ui_tests.rs` 新增 5 项（session_phase 各态、ui_snapshot、send_prompt 恢复、awaiting 超时/Esc、dock 自动回主区），共 210 passed。


## 第五十三轮（2026-12-30）：overlay 栈 / 单一 Esc 分发 / MainSurface 解析

- `app.rs`：`enum MainSurface { Chat, File{path}, Diff{path}, AgentDetail{key}, NewAgentForm, Team }` + `NativeApp::resolve_surface()`（按 left_view / team 放置 / agents.selected / active_tab / split_file 单函数解析）与 `blocking_modal_active()`（待审批 / 提问 / consent、未保存关闭确认、删除会话确认）。
- `ui/mod.rs`：`dispatch_escape` 单一 Esc 分发（审批/提问/consent → 删除会话确认 → 未保存确认 → 命令面板 → 拖拽（chat_drag 再 rail_drag）→ 临时菜单/弹层 → 非阻塞浮窗 → 设置窗口（仅前台/窗口存活时）→ 主窗口（取消等待启动 / 中止回合 / 清空队列））；`draw_main` / `draw_chat_column` / `draw_docked_main` 统一按 `MainSurface` 分发。
- `ui/overlays.rs`：`window_order()` 显式窗口栈（阻塞模态在最上层且每帧置顶，由 `draw_blocking_modals` 最后绘制）；删除会话确认的重复 Esc 处理移除。
- `ui/palette.rs`：`blocking_modal_active()` 时命令面板拒绝打开/绘制，移除本地 Esc 兜底；`ui/sidebar.rs`：`select_view` 清空 `agents.selected`，rail 拖拽仅当 `rail_drag` 仍活跃时才提交落位（Esc 取消后松手无效）；`ui/settings.rs`：`close_settings` 供分发器复用；`ui/title_search.rs` / `ui/titlebar.rs` 搜索 Enter/点击/下拉在阻塞模态期间禁用；`ui/help.rs` 移除重复 Esc 兜底。
- 测试：`ui_tests.rs` 新增 5 项（删除确认 Esc 只关确认不取消回合；审批模态下命令面板不可打开/不绘制；主窗口 Esc 不关闭被埋藏的设置；Esc 清除 rail_drag 且松手不提交；resolve_surface 覆盖 agents 选中与各 rail 视图），共 216 passed。

## 第五十四轮（2026-12-30）：调用追踪（Agent Trace）窗口 + 捕获代理

- 新 `src/trace_service.rs`：本地回环捕获代理生命周期 `TraceCapture`（`start_with(config_dir, 127.0.0.1:0)` / `stopped` / `stop` / `status()` → `TraceCaptureStatus{running, addr, claude_url, codex_url, capture_dir, error}`；路由 `/a/claude` 与 `/a/codex`，上游解析 `resolve_claude_upstream`（`ANTHROPIC_BASE_URL` > `~/.claude/settings.json` 的 `env.ANTHROPIC_BASE_URL` > `https://api.anthropic.com`）与 `resolve_codex_upstream`（`~/.codex/config.toml` 的 `model_provider` + `[model_providers.<name>] base_url` > `https://api.openai.com/v1`）；启动时设置 `TEA_CAPTURE_CLAUDE_BASE_URL` / `TEA_CAPTURE_CODEX_BASE_URL`（供 `tea-agents` 给 Claude Code 注入 `ANTHROPIC_BASE_URL`、给 Codex 传 `-c model_providers.<name>.base_url=…`），停止或失败时移除）；`JsonlSink` 写到 `<config dir>/agent-trace/captured-claude.jsonl` / `captured-codex.jsonl`；`record_from_exchange` 把捕获交换转为 `tea_trace::TraceRecord`（Anthropic / OpenAI Responses / chat 请求字段与摘要）；查看器数据 API `list_trace_sessions_in(_with_homes)`（Tea 会话 + Claude Code 转录 + Codex rollout + 捕获文件，按更新时间倒序）与 `load_trace_records`（按需加载）。
- `src/settings.rs`：`UiSettings::agent_trace_capture: bool`（serde 默认 **true**，旧 `ui_config.json` 缺省即开启）；`app.rs`：`NativeApp.trace_capture` 启动时按设置启动/停止（测试构建不启动），`set_agent_trace_capture(enabled)` 持久化并启动/停止代理。
- 新 `src/ui/trace.rs`：独立 viewport 窗口 `tea-trace-window`（1040×700、最小 720×480、可缩放、非 DAP 调试窗口；`TEA_UI_STATE=trace=1` 启动即打开）；左侧会话列表（Tea / Claude Code / Codex / Captured 来源徽标 + 记录数），右侧记录列表（角色 chips：main / planner / verifier / compaction / subagent / side_query / other；关键字搜索经 `tea_trace::search` 显示命中片段）与完整详情（用户输入、请求的 model / params / system / messages / tools、思考 + signature、回答、工具调用名称 + 参数、工具结果、finish_reason、usage、note），全部只读可选中并带 Copy 按钮。
- `src/ui/settings.rs`：Data 组新增 **Agent Trace / 调用追踪** 页（捕获代理开关、运行状态/路由 URL/错误、**Open Agent Trace window** 按钮）；i18n `remediation.json` 6 语言各 +34 键（共 531，键集一致）。
- 测试：`trace_service` 13 项（上游解析、代理启动与环境变量、回环假上游捕获、交换→记录转换、会话列表/加载）+ `ui_tests.rs` 4 项（设置页开关与打开窗口、列表/加载/搜索/角色筛选/详情、TEA_UI_STATE、原生 viewport 关闭重开）；`cargo test -p tea-native` **234 passed**。

## 第五十六轮（2026-12-31）：Plugins 页 IDE 扩展标签（VS Code 兼容）

- `src/app.rs` 新增 `PluginsTab::{Agent, Ide}` 与 `ide_ext: CatalogState`、`ide_ext_runtime`，`load_ide_extensions` 同步读取 `tea_ext::ExtensionsStore`（`<config_dir>/extensions` 已安装 + 本机 VS Code 系候选），`ide_ext_install` / `ide_ext_action` 负责导入与启用/停用/卸载（均保持与 `<config_dir>/plugins` 的 Agent 插件隔离）。
- `src/ui/sidebar.rs`：`draw_plugins_tabs`（`Agent plugins` / `IDE extensions` 分段标签）、IDE 扩展工具栏（搜索 + 运行时状态 + 默认停用提示）与列表（紧凑行 + `VS Code`/`Disabled` 徽标 + 小「安装」按钮或齿轮菜单）；`src/ui/settings.rs` 的 Plugins 页同样切换两个标签；`src/ui/catalog_detail.rs` / `src/ui/overlays.rs` / `src/ui/mod.rs` 增加 `CatalogKind::IdeExtension` 详情元数据（contributes、引擎、运行时、兼容性、官网/仓库）与齿轮动作（启用/停用、卸载）。
- 测试：`ui_tests/settings.rs` 新增 `plugins_tabs_separate_agent_plugins_and_ide_extensions`（标签隔离、紧凑行徽标、详情标签、齿轮启用/卸载、候选导入默认停用、搜索过滤、设置页同标签）。

## 第五十六轮补充（2026-12-31）：文本选区右键菜单 + PTC 失败详情 + macOS 测试稳定化

- `src/selection.rs`：选区状态记录屏幕坐标包围盒（`SelectionInfo.bounds`），供右键命中高亮文本判断。
- `src/ui/mod.rs`：`draw_selection_menu` 在 `finish_frame` 后绘制；右键高亮文本弹出菜单：「加入对话」（`quote_to_composer`）、「复制」（`ctx.copy_text`）、「旁问」（`open_side_question`）；空白点击/Esc 关闭；`app.selection_menu{,_rect,_hits}` 记录供无头测试使用。
- `src/state.rs`：`ptc/dispatch` 失败通知追加 `result.preview` 首行（最多 200 字符），显示具体工具错误原因。
- `src/ui/overlays.rs`：审批弹窗为页脚预留高度由 160 增到 188，macOS 字体度量下也能装入 640px 最小高度。
- `src/ui_tests/chat.rs`：新增 `right_click_on_selected_text_opens_menu_with_add_copy_and_side_question`；`src/ui_tests/misc.rs`：`+ New prompt` 点击实际绘制文本矩形、macOS 跳过手绘边缘缩放断言；`src/ui_tests/settings.rs`：IDE 扩展 UI 测试（原 `ui_tests.rs` 追加测试迁移至拆分后的模块）。
