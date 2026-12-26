# tessera-native — 纯 Rust 原生桌面 IDE

Tessera 的桌面端，**全部用 Rust 编写**：`eframe / egui` + `glow`（OpenGL）原生渲染，没有 WebView、HTML、CSS、JavaScript、TypeScript 或 React。
应用本体是一个 Rust 二进制，通过 JSONL RPC 驱动 `tessera rpc` sidecar（与 CLI / TUI 共用同一内核）。

## 模块

| 文件 | 作用 |
|---|---|
| `src/main.rs` | 入口：窗口选项（无边框 / 透明 overlay 标题栏）、初始尺寸与位置（工作区居中）、应用图标、`eframe::App` |
| `src/app.rs` | 应用状态与动作：会话启动、RPC 请求 / 响应、工作区、文件、搜索、Quick Open、终端、服务商档案、审批、任务编排 |
| `src/state.rs` | 聊天状态机（RPC 记录 / 会话事件 → 时间线条目，移植自旧版 `store.js` 的行为）；单元测试 |
| `src/theme.rs` | 4 套配色（默认 / 米黄 / 豆沙绿 `#C7EDCC` / 纯黑）与 egui `Visuals`、圆角、间距 |
| `src/i18n.rs` + `i18n/*.json` | 7 种语言（zh 为源字典，另含 ja / ko / ru / fr / de；zh 含原生端新增词条） |
| `src/icons.rs` | 用 egui `Painter` 直接绘制的矢量图标（不依赖字体图标） |
| `src/fonts.rs` | 启动时探测系统字体（CJK / 韩文 / 等宽），不内嵌字体文件 |
| `src/platform.rs` | 初始窗口放置（Windows 工作区 `SPI_GETWORKAREA` + DPI；其它平台回退）与 Windows 11 圆角偏好（DWM corner preference） |
| `src/rpc.rs` | sidecar 进程管理（stdin / stdout / stderr 线程 + `UiMsg` 通道）、后台 CLI 调用、终端进程 |
| `src/diff.rs` | 统一 diff → 结构化 JSON（Changes 视图） |
| `src/settings.rs` | `<配置目录>/native-ui.json`（主题 / 语言 / 面板宽度 / 最近工作区 / 默认选项 / Prompts） |
| `src/ui/mod.rs` | 根布局、快捷键、面板拖拽调宽、窗口边缘缩放 |
| `src/ui/titlebar.rs` | 自绘标题栏：品牌图标、命令中心（工作区名 → Quick Open）、布局开关、窗口控制按钮、拖拽 / 双击最大化 |
| `src/ui/sidebar.rs` | 活动栏 + 左侧栏：会话列表、搜索（Files / Symbols / Sessions / Content）、Changes、文件树、Skills、Plugins、Prompts |
| `src/ui/chat.rs` | 顶栏（标签页 / 审批铃 / Problems / Quick Open）、时间线（消息 / 工具卡 / Plan / 通知 / Outcome / 流式）、Composer 与弹层（工作区 / 上下文用量 / 模型） |
| `src/ui/editor.rs` | 文本编辑器（行号 / 跳转 / 保存）与 Office 结构预览（docx / pptx / xlsx） |
| `src/ui/right.rs` | 右侧栏（Items / Activity）+ 底部终端 dock（拖拽调高） |
| `src/ui/settings.rs` | 设置：左侧分类栏（返回 / 外观与语言 / 模型与 API / 新会话设置 / 工作区信任 / Host、余额与当前会话）+ 右侧内容页 |
| `src/ui/quick.rs` | Quick Open 面板（文件 + 符号，键盘选择） |
| `src/ui/overlays.rs` | Toast、审批模态框、会话菜单、Fork/Rewind 对话框、Item 编辑、目录详情、Prompt 编辑 |
| `src/ui_tests.rs` | 无头 UI 测试（合成 egui 事件驱动 `ui::draw`；不移动系统鼠标 / 不抢焦点） |

## 跨平台与窗口行为

- **自绘标题栏**：Windows / Linux 为无边框窗口，标题栏与窗口控制按钮由 egui 绘制；移动 / 最大化通过 `ViewportCommand::StartDrag` / `Maximized`，缩放通过边缘 `BeginResize`。**不使用任何 OS 原生标题栏着色 API**（Windows DWM caption 着色等）。
- **窗口放置**：Windows 下用 `SystemParametersInfoW(SPI_GETWORKAREA)` 取工作区（不含任务栏），按 DPI 换算后取 86% 尺寸并居中；其它平台回退到 eframe 居中。窗口不置顶、不改变 Z 序、不锁定鼠标。
- **圆角**：Windows 11 通过 `DwmSetWindowAttribute(DWMWA_WINDOW_CORNER_PREFERENCE, ROUND)` 请求系统圆角；macOS 用系统装饰窗口（原生红绿灯 + 圆角）；Windows 10 / 其它 Linux 窗口管理器下为直角（可回退）。
- **图标**：`icons/icon-128.png` 通过 `ViewportBuilder::with_icon` 设为窗口 / 任务栏图标。

## 构建与测试

```bash
source scripts/env.sh
cargo build --release -p tessera-native     # $CARGO_TARGET_DIR/release/tessera-native.exe（约 25 MB）
cargo test -p tessera-native                # 12 个用例
```

`Cargo.toml` 中 `[profile.release.package.tessera-native]` 开启 `opt-level=3`、`codegen-units=1`、`strip=true`（只影响本 crate）。

**Windows GNU 工具链注意事项**：egui/winit 依赖的 `windows-sys` 0.52/0.48 import 库（`libwindows.0.52.0.a` / `libwindows.0.48.5.a`）需要放在 `C:/rust-dlltool/winapi-libs`（ASCII 路径），否则 GNU ld 无法从含中文的用户目录读取。

## 实测（Windows 11 / 1920×1080 @125%，release 构建）

| 指标 | tessera-native | 旧版 Tauri（对照，同为 release） |
|---|---|---|
| 启动到窗口可见 | ~536 ms | ~1801 ms |
| 空闲工作集 | 189.7 MB（1 个进程，22 线程） | 392.5 MB（主进程 + 6 个 WebView2 进程） |
| 私有内存 | 244.2 MB | 251 MB |
| 可执行文件 | 25.4 MB | 38.1 MB（另需 WebView2 运行时） |
| 窗口矩形 | 135,71–1786,949（底边高于任务栏） | 125,26–1794,1002 |

## 已知限制

- Debug（DAP）面板未移植；编辑器为纯文本（无语法高亮 / 补全）。
- 终端是行式 stdin/stdout（不是 PTY），Windows 下为 PowerShell / cmd。
- 子代理只显示计数；未实现参考价与上下文窗口提示（原生端未移植 pricing 表）。
- Linux / macOS 未经真机验证（字体回退、圆角与交通灯布局仅按平台分支实现）。
