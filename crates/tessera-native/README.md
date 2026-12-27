# tessera-native — 纯 Rust 原生桌面 IDE

Tessera 的桌面端，**全部用 Rust 编写**：`eframe / egui` + `glow`（OpenGL）原生渲染，没有 WebView、HTML、CSS、JavaScript、TypeScript 或 React。
应用本体是一个 Rust 二进制，通过 JSONL RPC 驱动 `tessera rpc` sidecar（与 CLI / TUI 共用同一内核）。

> **UI 布局总览以 [README.md](../../README.md) 的「桌面端 IDE」一节为准（单一来源）**；本文件只记录 crate 结构、跨平台窗口行为、构建测试与实测数据，避免重复维护 UI 描述。

## 模块

| 文件 | 作用 |
|---|---|
| `src/main.rs` | 入口：窗口选项（自绘标题栏 / macOS 原生红绿灯）、初始尺寸与位置（工作区居中）、应用图标、`eframe::App` |
| `src/app.rs` | 应用状态与动作：会话启动、RPC 请求 / 响应、工作区、文件、标题栏统一搜索（四路并发 + 分层排序）、终端、服务商档案、审批、任务编排、Debug 动作；`LeftView` / `RightTab` / `SettingsPage` 枚举 |
| `src/state.rs` | 聊天状态机（RPC 记录 / 会话事件 → 时间线条目，含用量 / 子代理 tokens / `read_only` / 回答耗时）；单元测试 |
| `src/theme.rs` | 4 套配色（默认 / 米黄 / 豆沙绿 `#C7EDCC` / 纯黑）、绿色系品牌令牌、语法高亮色 `syn_*`、egui `Visuals`、圆角、间距 |
| `src/i18n.rs` + `i18n/*.json` | 7 种语言（zh 为源字典，另含 ja / ko / ru / fr / de，同为 938 键）；首次启动跟随系统语言（Windows `GetUserDefaultUILanguage`，其它平台 `LANG`） |
| `src/icons.rs` | 用 egui `Painter` 直接绘制的矢量图标（学士帽 `Skills` 图标、`Plugins` 插头、`Files` 文件夹、`Changes` 差异、`Sparkle` 星光、`ChatNew` 新对话、手写体 "Tea" 品牌瓦片） |
| `src/fonts.rs` | 启动时探测系统字体（CJK / 韩文 / 等宽 / 手写体品牌字族），不内嵌字体文件 |
| `src/folder_picker.rs` | 系统原生文件夹选择对话框（Windows `IFileOpenDialog`，raw-dylib FFI 无新依赖；后台线程调用；非 Windows 返回 `None`）与 5 个不弹窗单测 |
| `src/platform.rs` | 初始窗口放置（Windows 工作区 `SPI_GETWORKAREA` + DPI；其它平台回退）、Windows 11 圆角偏好（DWM corner preference）、Windows 系统 UI 语言 |
| `src/rpc.rs` | sidecar 进程管理（stdin / stdout / stderr 线程 + `UiMsg` 通道）、后台 CLI 调用、终端进程 |
| `src/diff.rs` | 统一 diff → 结构化 JSON（Changes 视图） |
| `src/debug.rs` | 进程内 DAP 引擎：独立工作线程（tokio + `tessera-dap`）持有 `DebugRegistry`（多会话、条件断点、实时断点同步、监视表达式），UI 读 JSON 快照；含 `tessera-fake-dap` 端到端测试 |
| `src/pricing.rs` | 模型参考价（CNY / 1M tokens）、上下文窗口、token / 耗时 / 费用格式化；单元测试 |
| `src/syntax.rs` | 轻量词法语法高亮（Rust / Python / JS / TS / C / C++ / JSON / Markdown）；单元测试 |
| `src/settings.rs` | `<配置目录>/native-ui.json`（主题 / 语言 / `left_view` / `layout_version` / 面板宽度 / `right_open` / 最近工作区 / 默认选项 / Prompts / 折叠状态 / Debug 表单·断点·监视） |
| `src/ui/mod.rs` | 根布局（左侧活动栏 + 侧边栏 / 主列 / 右侧栏，窄窗抽屉；活动栏常驻）、快捷键（含 Ctrl+P 聚焦标题栏搜索、Ctrl+, 设置、F5 / Shift+F5 / F10 / F11 / Shift+F11）、搜索防抖与点击外部关闭下拉、`text_field`（统一 28px 单行输入框：`min_size(0,28)` + 垂直居中）、`button_width` / `FIELD_PAD_X`（行宽分配）、`solid_scroll_style`（侧栏滚动条占位不压控件）、`RIGHT_W_MIN` = 280 / `RIGHT_W_MAX` = 460、`truncate_width` 等按像素截断的辅助、面板拖拽调宽、窗口边缘缩放 |
| `src/ui/titlebar.rs` | 自绘标题栏：Tea 品牌图标、**内嵌全局搜索框**（放大镜 + 单行输入 + 键盘 ↑/↓/Enter/Esc）、布局开关（主侧栏 / 终端 / 右侧栏）、窗口控制按钮、拖拽 / 双击最大化 |
| `src/ui/title_search.rs` | 标题栏搜索结果下拉：按 **文件（8）→ 符号（5）→ 内容（5）→ 会话（3）** 分组 + 数量；选中高亮 / 悬停、居中滚动、点击打开（文件 / 跳行 / 恢复会话）；`Searching…` / 错误 / `No matches` 空态；滚动区按内容高度补齐（修复 Area 内 ScrollArea 被上一帧高度截断） |
| `src/ui/sidebar.rs` | 左侧 **活动栏**（`draw_rail`：46px 常驻圆角竖条，位于标题栏 Tea 图标正下方，图标 技能（学士帽）/ 插件 / 文件 / 更改；当前视图高亮；点击当前图标折叠侧边栏；悬停显示视图名）+ **侧边栏**（头部 = 当前视图标题 + 刷新；全高视图内容 Skills / Plugins / Files / Changes；底部 `对话 · N` 对话历史（折叠 / `+` 新建对话 / 刷新 / 会话行 `⋯`）；底部 `⚙ 设置` + `● 本地`） |
| `src/ui/debug.rs` | Debug（DAP）面板（右侧栏默认标签）：Program / Args / Adapter、启动 / 停止、传输控制、断点（条件编辑 / 添加 / 删除）、调用栈、Variables、Evaluate、Watch；所有输入框使用统一 `text_field`（28px 高、12px 等宽字），与按钮同高、按行宽分配 |
| `src/ui/chat.rs` | 顶栏（标签页 / 审批铃 / Problems / 搜索按钮 → 聚焦标题栏搜索框）、时间线（消息 / 工具卡 / Plan / 通知 / Outcome / 流式 + 回答用量脚注）、Composer（Enter 发送 / Shift+Enter 换行、`↑/↓` 回填已发送消息）与底边锚定弹层（工作区：路径输入 +「选择文件夹…」系统对话框 + 最近工作区；上下文分类用量；模型弹层：厂商下拉 + **模型下拉列出当前服务商全部可用模型**（`provider_model_choices`）+ 请求地址；子代理；活动任务）、Task Item 选择（无 Item 时静态 Inbox / 有 Item 时下拉 + 新建 Item） |
| `src/ui/editor.rs` | 文本编辑器（行号、语法高亮、断点 gutter 点击切换、跳转 / 保存）与 Office 结构预览（docx / pptx / xlsx） |
| `src/ui/right.rs` | 右侧栏：标签 `调试 / Items / Activity`（默认 调试）+ 底部终端 dock（拖拽调高，可「在编辑器标签页打开」）；全宽终端标签页与 dock 共用的 `draw_terminal`（工具栏 / 错误条 / 空状态 / 圆角命令输入框） |
| `src/ui/settings.rs` | 设置：左侧分类栏（底部状态摘要：主题·语言 / 服务商数 / 策略 / 信任；返回 / 外观与语言 / 模型与 API / 提示词 / 新会话设置 / 工作区信任 / Host、余额与当前会话）+ 右侧内容页（卡片标题可折叠并记忆）；**提示词页**（新建 / 使用 / 编辑 / 删除）；服务商编辑页含「可用模型」多选（✓ 已选 / ★ 默认 / 全选 / 清空，随档案保存）；主题选项为各主题画布色的纯色卡片；`text_field` 统一输入框高度 / 字体 |
| `src/ui/overlays.rs` | Toast、审批模态框、会话菜单、Fork/Rewind 对话框、Item 编辑、目录详情、Prompt 编辑 |
| `src/ui_tests.rs` | 无头 UI 测试（合成 egui 事件驱动 `ui::draw`；不移动系统鼠标 / 不抢焦点）：标题栏布局开关、`Ctrl+P` 聚焦标题栏搜索框 → 输入 → 下拉（文件 + 内容分组高度）→ Enter 打开、活动栏图标切换 / 点击当前图标折叠侧边栏 / 窄窗打开侧边栏浮层、对话历史 `+` 新建对话与折叠展开、设置分类与提示词页、编辑器打开 / 保存、Composer（Enter 发送、↑/↓ 历史回填与草稿恢复）、服务商模型列表保存与聊天模型下拉选项、右侧默认调试标签与断点、Items / Activity、终端无工作区本地化错误 |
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
cargo test -p tessera-native                # 31 个用例
cargo xtask make-icon                       # 重新生成绿色 "Tea" 艺术字图标（icons/*.png + icon.ico）
cargo xtask release-check                   # 全量门禁（含本 crate 测试）
```

`Cargo.toml` 中 `[profile.release.package.tessera-native]` 开启 `opt-level=3`、`codegen-units=1`、`strip=true`（只影响本 crate）。Windows 下 `build.rs` 用 `windres` 把 `icons/icon.ico` 编进 exe 资源：查找顺序为 `$WINDRES` → `PATH` 里的 `windres`/`windres.exe` → 常见 MinGW/MSYS2 安装目录（`C:/msys2/mingw64/bin`、`C:/msys64/mingw64/bin`、`C:/mingw64/bin` 等），都找不到也能编译，只是 exe 没有资源图标。

**Windows GNU 工具链注意事项**：本仓库的 `.cargo/config.toml` 不含机器相关路径——需要 `--sysroot` / `-L C:/rust-dlltool/winapi-libs` / 自定义 `CC_*` 的机器请把这些写进用户级 `$CARGO_HOME/config.toml`（见主 README「构建 → 环境要求」）。egui/winit 依赖的 `windows-sys` 0.52/0.48 import 库（`libwindows.0.52.0.a` / `libwindows.0.48.5.a`）需放在 ASCII 路径（如 `C:/rust-dlltool/winapi-libs`），否则 GNU ld 无法从含中文的用户目录读取。

## 测试覆盖

- 单元测试：主题、状态机、i18n（6 份词典键集合与 zh 完全一致、无空译文）、diff、pricing、语法高亮、平台语言映射、DAP 引擎（`tessera-fake-dap` 端到端：启动 → 断点 → 帧 / Locals / Watch → Evaluate → 单步 → 带条件断点实时同步 → 终止）。
- 无头 UI 测试 `ui_tests.rs::headless_ui_flow`：初始状态（右侧栏打开、默认 调试、左侧 技能）、标题栏主侧栏 / 终端 / 右侧栏开关、左侧活动栏图标 `技能 / 插件 / 文件 / 更改` 切换、点击当前活动栏图标折叠侧边栏并再次点击重开、对话历史 `+` 新建对话 / 折叠 / 展开、底部设置行、设置分类栏（含第三行 → 提示词）与关闭、Ctrl+, 打开设置、工作区文件树、Ctrl+P 聚焦标题栏搜索框 → 输入 `hello` → 下拉出现且高度容纳 文件 + 内容 两组 → Enter 打开文件、Ctrl+S 写入磁盘、Composer 输入、右侧 Debug 断点增删改、右侧 Items / Activity 标签、终端标签页（无工作区时本地化错误）、设置卡片折叠状态、窄窗（800×700）活动栏打开侧边栏浮层。
- 搜索排序单元测试（`app.rs`）：文件命中按 名称精确 > 词干前缀 > 名称包含 > 模糊 排序；符号命中按分层与名称长度排序。

## 实测（Windows 11 / 1920×1080 @125%，release 构建）

| 指标 | tessera-native | 旧版 Tauri（对照，同为 release） |
|---|---|---|
| 启动到窗口可见 | ~536 ms | ~1801 ms |
| 空闲工作集 | 189.7 MB（1 个进程，22 线程） | 392.5 MB（主进程 + 6 个 WebView2 进程） |
| 私有内存 | 244.2 MB | 251 MB |
| 可执行文件 | 25.4 MB | 38.1 MB（另需 WebView2 运行时） |
| 窗口矩形 | 135,71–1786,949（底边高于任务栏） | 125,26–1794,1002 |

## 已知限制

- 编辑器是轻量词法语法高亮（无 LSP 补全 / 跳转）；Debug 面板变量只展开一层，界面只编辑 `condition`（`hitCondition` / `logMessage` 在 `debug` 工具与 `tessera debug --break` 中可用）。
- 终端是行式 stdin/stdout（不是 PTY），Windows 下为 PowerShell / cmd。
- 标题栏搜索只有下拉结果（分组上限 文件 8 / 符号 5 / 内容 5 / 会话 3），没有独立的结果分页；Quick Open 已并入该搜索框。
- 左侧活动栏只放 4 个左侧视图（技能 / 插件 / 文件 / 更改）；设置入口仍在侧边栏底部的 `⚙ 设置` 行（不在活动栏底部）；侧边栏折叠后活动栏不显示当前视图高亮（与 VS Code 一致）。
- 侧边栏 / 右侧栏内容区使用 solid 滚动条（占 10px 槽，静止时几乎不可见）；右侧栏最窄 280px（保证标签行在所有语言下不与关闭按钮重叠）。
- Linux / macOS 未经真机验证（字体回退、圆角与交通灯布局仅按平台分支实现）。
