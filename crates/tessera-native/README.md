# tessera-native — 纯 Rust 原生桌面 IDE

Tessera 的桌面端，**全部用 Rust 编写**：`eframe / egui` + `glow`（OpenGL）原生渲染，没有 WebView、HTML、CSS、JavaScript、TypeScript 或 React。
应用本体是一个 Rust 二进制，通过 JSONL RPC 驱动 `tessera rpc` sidecar（与 CLI / TUI 共用同一内核）。

## 模块

| 文件 | 作用 |
|---|---|
| `src/main.rs` | 入口：窗口选项（自绘标题栏 / macOS 原生红绿灯）、初始尺寸与位置（工作区居中）、应用图标、`eframe::App` |
| `src/app.rs` | 应用状态与动作：会话启动、RPC 请求 / 响应、工作区、文件、搜索、Quick Open、终端、服务商档案、审批、任务编排、Debug 动作 |
| `src/state.rs` | 聊天状态机（RPC 记录 / 会话事件 → 时间线条目，含用量 / 子代理 tokens / `read_only` / 回答耗时）；单元测试 |
| `src/theme.rs` | 4 套配色（默认 / 米黄 / 豆沙绿 `#C7EDCC` / 纯黑）、绿色系品牌令牌、语法高亮色 `syn_*`、egui `Visuals`、圆角、间距 |
| `src/i18n.rs` + `i18n/*.json` | 7 种语言（zh 为源字典，另含 ja / ko / ru / fr / de，同为 916 键）；首次启动跟随系统语言（Windows `GetUserDefaultUILanguage`，其它平台 `LANG`） |
| `src/icons.rs` | 用 egui `Painter` 直接绘制的矢量图标（含学士帽 Skills 图标、`ChatNew` 新对话图标、手写体 "Tea" 品牌瓦片） |
| `src/fonts.rs` | 启动时探测系统字体（CJK / 韩文 / 等宽 / 手写体品牌字族），不内嵌字体文件 |
| `src/platform.rs` | 初始窗口放置（Windows 工作区 `SPI_GETWORKAREA` + DPI；其它平台回退）、Windows 11 圆角偏好（DWM corner preference）、Windows 系统 UI 语言 |
| `src/rpc.rs` | sidecar 进程管理（stdin / stdout / stderr 线程 + `UiMsg` 通道）、后台 CLI 调用、终端进程 |
| `src/diff.rs` | 统一 diff → 结构化 JSON（Changes 视图） |
| `src/debug.rs` | 进程内 DAP 引擎：独立工作线程（tokio + `tessera-dap`）持有 `DebugRegistry`（多会话、条件断点、实时断点同步、监视表达式），UI 读 JSON 快照；含 `tessera-fake-dap` 端到端测试 |
| `src/pricing.rs` | 模型参考价（CNY / 1M tokens）、上下文窗口、token / 耗时 / 费用格式化；单元测试 |
| `src/syntax.rs` | 轻量词法语法高亮（Rust / Python / JS / TS / C / C++ / JSON / Markdown）；单元测试 |
| `src/settings.rs` | `<配置目录>/native-ui.json`（主题 / 语言 / 面板宽度 / 最近工作区 / 默认选项 / Prompts / 折叠状态 / Debug 表单·断点·监视） |
| `src/ui/menu.rs` | 标题栏菜单栏（Tessera 自适应：文件 / 编辑 / 查看 / 转到 / 运行 / 终端 / 帮助 + `…` 溢出）：菜单项随会话 / 调试 / 面板状态启用与打勾；打开时悬停切换、Esc / 点击外部关闭；Edit 菜单恢复编辑器焦点（撤销 / 重做 / 全选注入按键，剪切 / 复制 / 粘贴走 `ViewportCommand::Request*`）；单元测试 |
| `src/ui/mod.rs` | 根布局（左侧 Goose 侧栏 / 主列 / 右侧栏，窄窗抽屉）、快捷键（含 Ctrl+, 设置、F5 / Shift+F5 / F10 / F11 / Shift+F11）、菜单外部点击关闭与焦点恢复、面板拖拽调宽、窗口边缘缩放 |
| `src/ui/titlebar.rs` | 自绘标题栏：品牌图标、菜单栏按钮（宽度不足时收进 `…`）、在剩余空间居中的命令中心（工作区名 → Quick Open）、布局开关、窗口控制按钮、拖拽 / 双击最大化 |
| `src/ui/sidebar.rs` | Goose 式单列左侧栏：折叠按钮（◧）、导航列表（`新对话` 高亮 + 搜索 / 更改 / 文件 / 调试 / 技能 / 提示词 / 插件）、`⌄ 对话` 会话列表（`⋯` 菜单、可折叠）、激活工具视图下方保留会话列表、底部 `⚙ 设置` + `● 本地` 指示 |
| `src/ui/debug.rs` | Debug（DAP）面板：Program / Args / Adapter、启动 / 停止、传输控制、断点（条件编辑 / 添加 / 删除）、调用栈、Variables、Evaluate、Watch |
| `src/ui/chat.rs` | 顶栏（标签页 / 审批铃 / Problems / Quick Open）、时间线（消息 / 工具卡 / Plan / 通知 / Outcome / 流式 + 回答用量脚注）、Composer 与弹层（工作区 / 上下文分类用量 / 模型 / 子代理 / 活动任务） |
| `src/ui/editor.rs` | 文本编辑器（行号、语法高亮、断点 gutter 点击切换、跳转 / 保存）与 Office 结构预览（docx / pptx / xlsx） |
| `src/ui/right.rs` | 右侧栏（Items / Activity）+ 底部终端 dock（拖拽调高，可「在编辑器标签页打开」） |
| `src/ui/settings.rs` | 设置：左侧分类栏（底部状态摘要：主题·语言 / 服务商数 / 策略 / 信任；返回 / 外观与语言 / 模型与 API / 新会话设置 / 工作区信任 / Host、余额与当前会话）+ 右侧内容页（卡片标题可折叠并记忆） |
| `src/ui/quick.rs` | Quick Open 面板（文件 + 符号，键盘选择） |
| `src/ui/overlays.rs` | Toast、审批模态框、会话菜单、Fork/Rewind 对话框、Item 编辑、目录详情、Prompt 编辑 |
| `src/ui_tests.rs` | 无头 UI 测试（合成 egui 事件驱动 `ui::draw`；不移动系统鼠标 / 不抢焦点）：标题栏开关、菜单栏（打开 / 悬停切换 / Esc / 外部点击 / 文件→设置 / 查看→视图 / 编辑→撤销 / 窄窗 `…` 溢出）、侧栏导航与折叠、Quick Open、编辑器、Composer、Debug 面板 |
| `build.rs` + `tessera.rc` | Windows 下用 `windres` 把 `icons/icon.ico` 编译为 exe 资源（图标）；找不到 windres 时跳过并警告 |

## 跨平台与窗口行为

- **自绘标题栏**：Windows / Linux 为无边框窗口，标题栏与窗口控制按钮由 egui 绘制；移动 / 最大化通过 `ViewportCommand::StartDrag` / `Maximized`，缩放通过边缘 `BeginResize`。**不使用任何 OS 原生标题栏着色 API**（Windows DWM caption 着色等）；macOS 保留系统红绿灯。
- **窗口放置**：Windows 下用 `SystemParametersInfoW(SPI_GETWORKAREA)` 取工作区（不含任务栏），按 DPI 换算后取 86% 尺寸并居中；其它平台回退到 eframe 居中。窗口不置顶、不改变 Z 序、不锁定鼠标。
- **启动不闪黑框**：eframe 先以隐藏窗口创建并渲染首帧，再显示窗口。
- **圆角**：Windows 11 通过 `DwmSetWindowAttribute(DWMWA_WINDOW_CORNER_PREFERENCE, ROUND)` 请求系统圆角；macOS 用系统装饰窗口；Windows 10 / 其它 Linux 窗口管理器下为直角。
- **图标**：`icons/icon.ico`（exe 资源）、`icons/icon-128.png`（窗口 / 任务栏）、`icons/icon.png`（256px）与界面品牌瓦片统一为绿色系手写体 "Tea"。由 `cargo xtask make-icon` 生成。

## 构建与测试

```bash
cargo build --release -p tessera-native     # 产物在 C:/tessera-target/release/tessera-native.exe（约 25 MB）
cargo test -p tessera-native                # 22 个用例
cargo xtask make-icon                       # 重新生成绿色 "Tea" 艺术字图标（icons/*.png + icon.ico）
cargo xtask release-check                   # 全量门禁（含本 crate 测试）
```

`Cargo.toml` 中 `[profile.release.package.tessera-native]` 开启 `opt-level=3`、`codegen-units=1`、`strip=true`（只影响本 crate）。Windows GNU 工具链需要 `windres`（默认 `C:/msys2-binutils/extract/mingw64/bin/windres.exe`，可用 `$WINDRES` 覆盖）来嵌入 exe 图标；没有它也能编译，只是 exe 没有资源图标。

**Windows GNU 工具链注意事项**：egui/winit 依赖的 `windows-sys` 0.52/0.48 import 库（`libwindows.0.52.0.a` / `libwindows.0.48.5.a`）需要放在 `C:/rust-dlltool/winapi-libs`（ASCII 路径），否则 GNU ld 无法从含中文的用户目录读取。

## 测试覆盖

- 单元测试：主题、状态机、i18n（6 份词典键集合与 zh 完全一致、无空译文）、diff、pricing、语法高亮、平台语言映射、DAP 引擎（`tessera-fake-dap` 端到端：启动 → 断点 → 帧 / Locals / Watch → Evaluate → 单步 → 带条件断点实时同步 → 终止）。
- 无头 UI 测试 `ui_tests.rs::headless_ui_flow`：标题栏侧栏 / 终端 / 右栏开关、菜单栏（打开、悬停切换、Esc / 外部点击关闭、文件 → 设置、查看 → 搜索 / 对话视图、编辑 → 撤销输入框内容、窄窗 `…` 溢出菜单）、Goose 侧栏导航行 / 新对话 / 底部设置行 / 会话折叠 / 头部折叠按钮、设置分类栏切换与关闭、工作区文件树、Ctrl+P Quick Open 搜索并打开文件、Ctrl+S 写入磁盘、Composer 输入、Debug 面板绘制与断点增删改、设置卡片折叠状态。
- 菜单单元测试（`ui/menu.rs`）：顶层标题翻译、各菜单命令与分隔符、视图面板打勾、调试菜单启用状态、问题导航启用、溢出菜单内容。

## 实测（Windows 11 / 1920×1080 @125%，release 构建）

| 指标 | tessera-native | 旧版 Tauri（对照，同为 release） |
|---|---|---|
| 启动到窗口可见 | ~536 ms | ~1801 ms |
| 空闲工作集 | 189.7 MB（1 个进程，22 线程） | 392.5 MB（主进程 + 6 个 WebView2 进程） |
| 私有内存 | 244.2 MB | 251 MB |
| 可执行文件 | 25.4 MB | 38.1 MB（另需 WebView2 运行时） |
| 窗口矩形 | 135,71–1786,949（底边高于任务栏） | 125,26–1794,1002 |

## 已知限制

- 菜单栏为鼠标操作（含快捷键提示与 Esc / 外部点击关闭），不含键盘方向键导航与 Alt 助记键。
- 编辑器是轻量词法语法高亮（无 LSP 补全 / 跳转）；Debug 面板变量只展开一层，界面只编辑 `condition`（`hitCondition` / `logMessage` 在 `debug` 工具与 `tessera debug --break` 中可用）。
- 终端是行式 stdin/stdout（不是 PTY），Windows 下为 PowerShell / cmd。
- Linux / macOS 未经真机验证（字体回退、圆角与交通灯布局仅按平台分支实现）。
