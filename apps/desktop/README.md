# Tessera Desktop (Phase 4 — first slice)

可安装桌面端：**Tauri 2 host（Rust） + React 19 / TypeScript 前端（esbuild 打包，MiniMax Code 风格 light 主题 + VS Code 风格活动栏） + CodeMirror 6 light 编辑器 + Items/Tasks 编排面板 + Skills/Plugins 管理器 + Debug 面板（DAP 调试） + Quick Open / Find in Files**，通过 JSONL RPC 驱动 `tessera rpc` sidecar。

```
apps/desktop/
  frontend-src/
    editor.js               CodeMirror 6 编辑器源码（light 主题；esbuild 打包 → dist/js/editor-bundle.js）
    src/main.tsx            入口：createRoot + controller.init()
    src/App.tsx             外壳（ActivityBar + TopBar/Tabs + Sidebar + Chat + Composer/TaskBar + FileTab + RightPanel + StatusBar + QuickOpen + Overlays/Settings）+ 全局快捷键（Ctrl+P / Ctrl+Shift+F / Ctrl+Shift+M / Ctrl+S）
    src/store.ts            外部 store（app reducer 结果 + UI slice）+ `useStore(selector, isEqual)`（useSyncExternalStore）
    src/controller.ts       RPC 客户端 + host 桥 + 全部异步动作（session/approval/workspace/file/save/sessions/trust/balance + orchestrator items/tasks + search/skills/plugins + settings/quick open + composer draft）
    src/logic.ts            对 dist/js 纯逻辑模块的类型化封装（store/rpc-client/format/mock-transport/host-*）
    src/util.ts             时间/相对时间/policy 标签/任务状态元数据
    src/types.ts, icons.tsx 类型 + 内联 SVG 图标（品牌为 "Tea" 字母瓦片 BrandMark）
    src/components/
      Shell.tsx             ActivityBar（52px rail：Chat / Search / Changes / Files / Debug / Skills / Plugins / Settings，底部 Mock|Local + "Tea" 品牌瓦片）、TopBar（标题/标签/QuickOpen 按钮/审批铃/Problems chip/policy chip/model chip/右栏开关）、Tabs、ConnPill
      Sidebar.tsx           上下文侧栏（Chats 会话 / Search / Changes / Files Explorer / Debug / Skills / Plugins 由 rail 切换；顶部工作区路径输入）
      SearchView.tsx        Find in Files（Aa/.* 开关、按文件分组、命中高亮、点击打开并跳转行列、错误与空态、indexed N files、Quick Open 入口）
      Catalog.tsx           SkillsView / PluginsView（搜索、All/Installed 过滤、卡片、Install / Installed ✓ / Remove、插件 enable 开关、详情模态展示 SKILL.md / manifest 与贡献计数）
      Chat.tsx              欢迎页（Tea 64 瓦片 + 标题 + 建议 chips）、蓝色用户气泡、浅灰助手气泡、推理折叠、工具卡、计划/验证/结果卡、流式气泡、working 行
      Composer.tsx          统一 composer（Chat | Task 切换、Item 选择器、Session settings pill、policy pill、模型 pill、圆形发送/停止按钮、textarea 自动增高）、TaskBar（待审批/运行中 chips + 汇总弹层）、StartOptionsPopover（#composer-start）
      RightPanel.tsx        "My items" / Activity 标签；In progress / Items（或 Ended）分组；Item 卡片（展开/编辑按钮、任务行、Materials chips）；TaskDetail（prompt/元数据/live stream/summary/report/files/verification/risks/Pause/Cancel/Steer）
      BottomPanel.tsx       ActivityPanel（Problems / Events / Output 子标签，右侧面板内）
      Settings.tsx          SettingsOverlay（Host / Trust & configuration / Provider balance / Session 居中卡片）
      Overlays.tsx          ApprovalModal（任务上下文 + Deny / Deny with feedback / Allow once / Allow for session / Always allow）、ItemModal（新建/编辑/删除 Item）、Toasts
      QuickOpen.tsx         Ctrl+P 浮层（fuzzy 文件名搜索、匹配高亮、↑↓ / Enter / Esc、indexed N files 状态）
      FileTab.tsx           CodeMirror（按需挂载/销毁、jumpTo、getCursor、dirty/Save）+ Office 结构预览卡片
      DebugView.tsx         Debug 面板（DAP：Launch 表单 / 断点列表与 Add at cursor / Continue·Next·Step In·Step Out·Pause / Call Stack / Variables / Evaluate·Watch / Output 日志；CollapsibleSection 分区）
      StatusBar.tsx         细状态栏（连接、session、workspace、usage、panel 开关）
  dist/                     构建产物（index.html 仅 `<div id="root">` + editor-bundle.js + app-bundle.js）
    index.html, styles.css  light 主题 CSS 变量 + 新布局（52px rail / 252px sidebar / 1fr main / 336px right panel；≤1080px 隐藏右栏、≤760px 隐藏侧栏）
    js/app-bundle.js        React 19 + 应用 + 纯逻辑模块的压缩 IIFE bundle（`npm run build:ui`，esbuild；479,023 B / 467.8 KiB，gzip 137,820 B ≙ 134.6 KiB）
    js/editor-bundle.js     CodeMirror 6 light 主题 + 语法高亮/搜索/折叠/自动补全/Mod-s 保存 + getCursor（`npm run build:editor`，839,972 B）
    js/store.js             纯 reducer（stream_delta、事件→时间线、审批队列、usage、orch items/tasks/streams + task_update/task_delta）——保留为 ESM 供 node 测试直接导入
    js/rpc-client.js        JSONL 解析、请求 id 关联、超时、退出 fail-closed、item_*/task_* 便捷方法
    js/mock-transport.js    浏览器内模拟 `tessera rpc`（聊天 turn + 审批 + diagnostics；orchestrator：种子 items/tasks、task_dispatch → running → approval → done/delta、cancel/pause/steer、item CRUD）
    js/host-browser.js      浏览器内虚拟工作区（文件含 examples/demo.py、office 预览、会话、信任 + search_files/search_content/skills_*/plugins_* mock 后端 + debug_launch/debug_action/debug_state 的页内 DAP 状态机）
    js/host-tauri.js        Tauri invoke / event 适配（window.__TAURI__；含 11 个 search/skills/plugins + 3 个 symbols/diff/sessions + 3 个 debug_launch/debug_action/debug_state invoke 命令）
    js/debug-util.js        Debug 面板纯函数（parseBreakpoint / formatBreakpoint / splitArgs / debugStatusLabel），供 node 测试直接导入
    js/format.js            Markdown/摘要/转义/格式化（纯函数）
  src-tauri/                Tauri 2 host（独立 workspace，不拖慢根 cargo test）
    src/main.rs             39 个命令（第十一轮 +debug_set_breakpoints + terminal_start/write/state/stop/clear）：RPC sidecar 管理、ws_set/get_root、fs_list/read/write、office_preview、sessions_list、session_branch、trust_status/set、provider_balance、app_info、search_files/search_content/skills_*/plugins_*（第六轮 11 个）、search_symbols/git_diff/sessions_search（第七轮 3 个）、debug_launch/debug_action/debug_state（第九轮 3 个，tessera-dap 会话，见下文 Debug 面板）
    src/fsops.rs            工作区受限文件操作（拒绝绝对路径/../symlink 逃逸；读 512KB 截断、写 2MB 上限）
    src/office_view.rs      真实 tessera-office 结构预览（docx 段落/表格、pptx 幻灯片、xlsx 表格网格）
    src/sidecar.rs          tessera 二进制定位 + `rpc` 参数构建（argv 直传，不经 shell）
    icons/                  新 "Tea" 字母图标资产（PIL 生成：icon.ico 16/32/48/128/256 + PNG）
  scripts/make_icon.py      图标生成器（Pillow）：浅天蓝渐变圆角瓦片 + 蓝色 "Tea" 字母 + 薄荷小圆点；写 ICO/PNG 并复制 favicon 到 dist/icon.png
  scripts/env.sh            本机桌面构建环境（GNU 工具链 PATH / RC / windres 预处理 shim）
  scripts/build-host.sh     本机离线构建脚本（sidecar + host）
  scripts/test-host.sh      本机 host 单元测试脚本（带同样环境）
  scripts/windres-shim/     GNU windres 预处理 shim（见下文）
  tests/                    Node 内置测试（50 个：format 6、rpc-client 9、store 9、orch-store 5、host-search 5、orca-ui 6、collapse 5、debug 5）
  package.json              `type: module`；devDependencies：React 19 + @types + TypeScript 5.9 + esbuild + CodeMirror 6；`npm run build` = build:editor + build:ui；`npm run typecheck`；`node --test` 50 用例
```

## 功能（UI 重设计后）

- **设计参考**：MiniMax Code 桌面端（airier 浅色布局、蓝色用户气泡、浅灰助手气泡、圆角卡片、右侧 My items 面板、composer 上方任务状态条）+ VS Code（52px 浅色活动栏 / 上下文侧栏 / Quick Open `Ctrl+P` / Find in Files `Ctrl+Shift+F` / `Ctrl+Shift+M` Problems）；仅参考布局与交互范式，代码全部自写。**light 配色**（CSS 变量）：canvas `#F7F9FC` + 顶部 `#F1F7FF` 渐变、surface `#FFFFFF`、border `#E7ECF3`、text `#1F2A37`、primary `#3B9BFF`/soft `#EAF4FF`、mint `#1FB6A6`、violet `#7C6CF0`、success `#16A36A`、warning `#D98A00`、danger `#E5484D`；无 dark/navy/black 面板；CodeMirror 6 也切换为 light 主题（白底、浅灰 gutter、蓝/绿/橙/紫语法色）。
- **品牌**：应用内品牌为简单字母标记 **"Tea"**（`BrandMark` SVG：浅天蓝渐变圆角瓦片 + 蓝色 "Tea" 字母；欢迎页 64px、头像 26px、rail 底部 30px、右栏标题 22px）；`dist/icon.png`、`src-tauri/icons/*`（ICO 16–256 / PNG）与 NSIS 安装器/卸载器图标已由 `scripts/make_icon.py` 重新生成为同款 "Tea" 浅色瓦片。
- **布局**：`52px` 活动栏（Chat / Search / Changes / Files / Debug / Skills / Plugins / Settings + 底部 `Mock`|`Local` 状态点 + "Tea" 瓦片；active 图标浅蓝底 `#EAF4FF`）；`252px` 上下文侧栏（随活动栏切换 Chats / Search / Changes / Files / Debug / Skills / Plugins；Debug 与 Changes 打开时分别加宽到 `340px` / `468px`；顶部总是显示工作区路径输入）；主区域（渐变 canvas + 顶栏 + Chat/文件标签视图 + 底部 composer dock + 26px 状态栏）；`336px` 右栏 "My items"（可折叠，顶栏/右栏按钮往返 `336px ↔ 0`）。
- **聊天**：欢迎页（Tea 64 + "Tessera makes work reliable." + 4 个建议 chip 点击填入 composer）；蓝色渐变用户气泡右对齐；浅灰助手气泡左对齐（`in·out·cache` 元信息、Reasoning 折叠卡）；白色圆角工具卡（图标圆 + 名称 + 参数摘要 + 状态 pill + 耗时/exit/预览）；紫色 tint Plan 卡、绿色/红色 tint Verify 卡、tint Outcome 卡；流式光标；working 行。
- **审批**：白色圆角模态（浅色遮罩 + backdrop blur 2px），显示 Tool/Action/Resource/Why、preview、可选反馈、不可记忆请求说明；**5 个按钮**：`Deny`、`Deny with feedback`（有反馈时高亮）、`Allow once`、`Allow for session`、`Always allow`（蓝 primary；rememberable=false 时后两者禁用）；任务审批额外显示 `Task · <标题>` 上下文 chip；顶栏审批铃数量；`document.title` 提示待审批。
- **Items / Tasks（编排层 UI）**：右栏 "My items" 分组 `In progress` / `Items`（有进行中任务时）或 `Ended`；Item 卡片（chevron 展开、标题 · N tasks、goal 单行、状态 `N to handle` / `N running` / 相对时间、编辑按钮；展开后任务行按状态着色：queued 空心点 / running 蓝色 spinner / waiting_approval 琥珀脉冲点 / paused / done 绿勾 / failed 红叉 / cancelled；Materials chips 来自任务 report.files，点击用现有 openFile 打开文件）；`+` 新建、编辑、删除 Item 模态（title / goal / brief / project path）；任务行点击进入 **Task detail**（Back、标题+状态、Item、Prompt、元数据 model/steps/tool_calls/tokens/cache%/duration/session/created、live output 流（来自 `task_delta` 缓冲）、summary、Report（files chips / verification 列表 / risks 列表）、error、Pause / Cancel（active 时）、Steer 输入框（running 时排队、paused/done/failed 时续跑、cancelled 禁用））。
- **任务派发与状态条**：composer 左下 `Chat | Task` 分段切换；Task 模式显示 Item 选择器（`Inbox` 默认 + 各 Item + `＋ New item…`），Enter/发送按钮调用 `task_dispatch`（mock 下无需先连会话；Tauri 下未连接则自动启动 sidecar）；清空输入并 toast `Task dispatched`。`TaskBar` 位于 composer 上方：有待审批任务显示琥珀 chip `Awaiting approval · <title>`（点击进入 Task detail）、有运行中/排队任务显示蓝色 spinner chip `Running · <title>`、右侧汇总 `N running · M pending` 可展开弹层（每行状态/ item / 已运行秒数 / Open item / 点击打开任务）。
- **Search + Quick Open**：`Search` 活动图标打开 Find in Files 侧栏（输入防抖 160ms；`Aa` 大小写、`.*` 正则开关；状态行 `N matches in M files · scanned K`、截断提示、`invalid regex` 错误；结果按文件分组，命中文本 `<mark>` 高亮；点击结果调用 `openProblem(path, line, col-1)` 打开文件并跳转行列）；`indexed N files` 状态（来自 `search_files`）；`Quick Open files by name` 入口按钮。`Ctrl+P` 打开 Quick Open 浮层（自动聚焦、fuzzy 文件名搜索 `search_files`、匹配字符蓝色高亮、↑↓ 选择 / Enter 打开 / Esc 关闭、鼠标 hover 选中、`indexed N files` + 快捷键提示 footer）；`Ctrl+Shift+F` 直接切到 Search 面板并聚焦输入；`Ctrl+Shift+M` 切换 Problems；空/错/加载态齐全。
- **Debug 面板（DAP，本轮新增）**：rail 的 bug 图标（Files 与 Skills 之间）→ 340px 侧栏 `DebugView`：顶部状态 pill（`Idle` / `Paused at add · examples/demo.py:4` / `Running…` / `Exited (0)`）+ adapter chip；`Launch`（Program、Arguments、Adapter (optional)、Stop on entry、Launch / Stop；Program 为空时禁用，打开面板时若当前文件是 `.py/.pyw/.rs/.c/.cc/.cpp/.cxx` 自动预填，否则用上次程序）；`Breakpoints`（输入 `path:line` 回车/Add、`Add at cursor` 用 `window.TesseraEditor.getCursor()` 或 textarea 回退读取当前行、删除/清空；launch 后按 adapter 返回的 `verified` 显示红点 ● / 灰叉 ✕ / 未验证 ○，badge `1/1`）；`Debugger`（Continue / Next / Step In / Step Out / Pause，badge 显示 stop reason；`Exited (0)` 提示条）；`Call Stack`（帧列表，点击打开文件并 `jumpTo` 该帧行，同时 `locals` 动作拉取该帧变量）；`Variables`（name = value · type）；`Evaluate / Watch`（表达式回车/Evaluate → `a*b → 6` 或内联错误，保留最近 30 条）；`Output`（默认折叠，badge 计数，Launch/Paused/step/eval/exited/terminate 日志带时间戳）。每次暂停自动打开并跳转到栈顶帧位置。
- **Skills 管理器**：rail `Skills` 图标 → 侧栏（搜索框 `Search skills…`、`All / Installed` 过滤 chip、刷新）；卡片含 icon、名称、来源 badge（Bundled / Installed / Project）、描述、`Install` 或 `Installed ✓ + Remove`；点击卡片打开详情模态（名称、来源+origin、描述、`SKILL.md` 内容、Install/Installed+Remove）；空/加载/错误态。`skills_search` / `skills_install` / `skills_remove`。
- **Plugins 管理器**：rail `Plugins` 图标 → 同构侧栏（`Search plugins…`、`All / Installed`、刷新）；卡片含名称、`vX.Y.Z`、来源 badge、描述、贡献计数（skills / hooks / mcp 图标+数字）、作者、`Install` 或 enable 开关 + `Enabled/Disabled` + `Remove`；详情模态展示 manifest 内容、贡献计数、enable 开关、Remove；`plugins_search` / `plugins_install` / `plugins_remove` / `plugins_set_enabled`。
- **工作区 / 文件 / 会话**：Files 侧栏懒加载目录树（`data-tree-file` / `data-tree-dir`、refresh）；文件标签打开 CodeMirror light 编辑器或 Office 结构预览（docx 4 段 1 表 / pptx 2 页 / xlsx 1 表 4 行，白色卡片风格）；编辑 dirty pill `modified`→`saved`、Save 按钮、`Ctrl+S`/`Mod-s` 保存、toast；Chats 侧栏会话卡片（id、outcome tag、prompt、meta、Resume / seq 输入 / Fork / Rewind）；右栏 Activity 标签：Problems（严重度图标、`file:line:col`、消息、code/source、点击跳转）、Events（最近 300 条、`content-visibility: auto`）、Output。
- **Settings**：rail 底部 Settings 图标打开居中 Settings sheet（Host / Trust & configuration + Effective config / Provider balance / Session），保留 `trust-allow`、`trust-revoke`、`refresh-balance`、`stop-session`、`refresh-settings` 等动作。
- **会话启动**：未连接时 composer 左下显示 `Session settings` pill（toggle `#composer-start` popover：provider / model / policy / context window / base_url（openai-compatible/anthropic）/ Planner / Verify 开关 / `#btn-start` / 错误提示 / resume chip）；直接发送 Chat 消息会自动启动 sidecar 再发送（mock 与 Tauri 均走 `startSession`）；连接后显示 policy pill（`workspace-write → Smart authorization`、`read-only → Read only`、`full-access → Full access`，title 提示原始 policy）与模型 pill。

## Host JS API（与 Rust Tauri 命令一一对应）

`host-tauri.js` 以 `invoke(<name>, args)` 调用以下命令；`host-browser.js` 提供同名 mock 实现（内存态，随页面重建）：

| JS 方法（`HostBridge`） | Tauri invoke 命令 | 参数 | 返回 |
|---|---|---|---|
| `search_files(args)` | `search_files` | `{ query, limit? }` | `{ files: [{ path, score? }], indexed }` |
| `search_content(args)` | `search_content` | `{ query, case_sensitive?, regex?, max_results? }` | `{ matches: [{ path, line, col, preview }], truncated, files_scanned? }`（line/col 1-based） |
| `skills_list()` | `skills_list` | `{}` | `{ skills: [{ name, description, path?, source, origin? }] }` |
| `skills_search(args)` | `skills_search` | `{ query }` | `{ results: [{ name, description, source, installed, origin?, content? }] }` |
| `skills_install(args)` | `skills_install` | `{ name?, path?, url? }` | `{ installed: { name, description, path } }` |
| `skills_remove(args)` | `skills_remove` | `{ name }` | `{ removed: true }` |
| `plugins_list()` | `plugins_list` | `{}` | `{ plugins: [{ name, version, description, author?, source, path, enabled, skills, hooks, mcp }] }` |
| `plugins_search(args)` | `plugins_search` | `{ query }` | `{ results: [{ name, version, description, author?, source, installed, enabled?, skills?, hooks?, mcp?, content? }] }` |
| `plugins_install(args)` | `plugins_install` | `{ name?, path?, url? }` | `{ installed: { name, version, description, path, enabled } }` |
| `plugins_remove(args)` | `plugins_remove` | `{ name }` | `{ removed: true }` |
| `plugins_set_enabled(args)` | `plugins_set_enabled` | `{ name, enabled }` | `{ plugin: {...} }` |
| `debug_launch(args)` | `debug_launch` | `{ program, args?, cwd?, adapter?, breakpoints?: [{ path, line }], stop_on_entry? }` | `{ running, state: 'stopped'\|'exited', adapter, program, breakpoints: { verified, total, items: [{ path, line, verified }] }, stopped?: { reason, thread_id, description?, text?, frame, frames, locals }, exited?: { detail, code } }` |
| `debug_action(args)` | `debug_action` | `{ action, expression?, frame_id?, thread_id?, timeout_ms? }`（action: `continue\|next\|step_in\|step_out\|pause\|stack\|locals\|eval\|threads\|terminate\|status`） | 控制类：`{ running, state: 'stopped', stopped }` / `{ running: false, state: 'exited', exited }` / 超时 `{ running: true, state: 'running', note }`；`stack` → `{ frames, thread_id }`；`locals` → `{ locals, frame_id }`；`eval` → `{ expression, result }` 或 `{ expression, error }`；`threads` → `{ threads: [{ id, name }] }`；`terminate` → `{ running: false }`；`status` → 同 `debug_state` |
| `debug_state()` | `debug_state` | `{}` | `{ running, state, adapter, program, breakpoints, stopped, exited }`；无会话时 `{ running: false, state: 'idle', adapter: null, program: null, breakpoints: { verified: 0, total: 0, items: [] }, stopped: null, exited: null }` |

`host-tauri.js` 会剔除值为 `undefined` 的可选参数再 invoke；`tests/host-search.test.mjs` / `tests/orca-ui.test.mjs` / `tests/debug.test.mjs` 用假 `tauri.core.invoke` 断言命令名与参数形状。Mock 种子：8 个文本/office 文件（`README.md`、`src/lib.rs`、`tests/demo.rs`、`examples/demo.py`、`docs/notes.md` + 3 个 office 文件）；技能 4 个（`commit-message` 已安装、`code-review-checklist`、`docx-report`、`release-notes` 项目技能）；插件 3 个（`office-kit` 已安装启用、`git-guard`、`mcp-bridge`）。

## 新 RPC / 状态扩展（orchestrator 前端部分）

- `dist/js/store.js`：`AppState.orch = { items, tasks, streams }`；`applyRecord` 处理 `task_update`（按 id upsert；终态 done/failed/cancelled/paused 清空 `streams[id]`；新 turn 从非 running 变 running 时清空旧 stream）、`task_delta`（按 task_id 累积，上限 120k 字符）、`approval_request.task_id`（可选，透传进 `pendingApprovals`）；`reduce` 新增 `orch/items`、`orch/tasks`、`orch/task`；`timeline/reset` 保留 items/tasks 仅清 streams；旧 sidecar 对 `item_*`/`task_*` 返回 unknown/invalid command 时不弹错误 toast。
- `dist/js/rpc-client.js`：新增 `itemList/itemCreate/itemUpdate/itemDelete/taskList/taskGet/taskDispatch/taskCancel/taskPause/taskSteer` 包装（底层仍 `send({type,...})`）。
- `dist/js/mock-transport.js`：实现上述全部命令 + 推送 `task_update` / `task_delta` / 带 `task_id` 的 `approval_request`；每个派发任务先 `queued → running → waiting_approval`（`cargo test` shell 审批）→ 批准后 `done`（report.files：`Release notes brief` item 为 `docs/notes.md`，其他为 `README.md`；verification 3 行；拒绝则 done + risk 提示）；支持 cancel / pause（中断 pending 审批）/ steer（运行中排队，paused/done/failed 续跑，cancelled 报错）/ item CRUD（删除 item 级联删除其任务）。
- `controller.ts` 中任务审批复用现有 `approval_response` 通道与 `pendingApprovals` 队列（`respondApproval` 同时支持 `deny` 与 `deny_with_feedback`；`approval/answer` 把二者都记为 `deny`）。

## 运行

### 1) 浏览器 mock 模式（无需构建，无需 Tauri）

```bash
cd "d:/My agent/tessera/apps/desktop"
python -m http.server 4173 --directory dist
# 打开 http://127.0.0.1:4173/
```

没有 `window.__TAURI__` 时自动使用 `host-browser.js` + `mock-transport.js`：虚拟工作区
（README/源码/示例 docx·pptx·xlsx）、模拟的完整 turn（plan → read → shell 审批 → verify → 结束，
或含 office_check 的 office 任务，或失败验证路径）、orchestrator 种子 Items/Tasks（Release notes brief
含已完成任务与 Materials）、search/skills/plugins mock 后端、会话列表/分叉/续跑、信任切换、
页内 DAP mock（`examples/demo.py`：断点/停靠/next·step_in·step_out/continue 退出/eval `a*b`→6）。
底部 rail 显示 `Mock` 状态点，不会假装连了真实 sidecar。

### 2) 原生 Tauri host（本机 Windows GNU 工具链，离线）

先决条件见 `../../README.md`（`C:/rust-gnu` junction、`C:/rust-dlltool`、`C:/tessera-target`）。另外，
Tauri 在 Windows 上编译资源文件（图标 + manifest）需要 GNU `windres`，而 rustup GNU 工具链不带：

- 本机从 `C:\msys2-binutils\binutils.pkg.tar.zst` 解出 `windres.exe` 到
  `C:/msys2-binutils/extract/mingw64/bin/windres.exe`；
- 该 windres 会用 `gcc -E` 预处理 `.rc`，而 rustup 自带 gcc 缺 cc1，所以用 `scripts/windres-shim/pp.py`
  做透传预处理器，并在 `C:/rust-res-tools/bin/gcc.bat` 放一个调用它的批处理；
- 通过环境变量 `RC` 指定 windres（`embed-resource` 识别 `RC_<target>` / `RC`）。

一键构建（内部已设置 PATH / RC / CARGO_TARGET_DIR）：

```bash
cd "d:/My agent/tessera/apps/desktop"
bash scripts/build-host.sh            # 先 cargo build -p tessera-cli，再 cargo build 桌面 host（离线）
# 运行（开发态）：host 自动寻找 TESSERA_BIN 或同目录 tessera.exe 或 target/{debug,release}/tessera.exe
TESSERA_BIN="C:/tessera-target/debug/tessera.exe" "C:/tessera-target/debug/tessera-desktop.exe"
```

说明：
- `dist/` 在 host 编译时由 tauri-codegen **嵌入**（`frontendDist: "../dist"`，非 devUrl），改前端后需重新
  `cargo build`。
- **NSIS 安装包（已产出，2026-12-26 15:32 用第十一轮代码重建（含 UI 调整 + 7 语言 UI + 第十二轮 UI 重设计 + 第十三轮）：右侧面板 Terminal 标签（PowerShell/cmd 持久 shell，Ctrl+` 开关）+ Debug 面板增强（多会话/条件断点/编辑器 gutter 断点/停止行高亮/F5·Shift+F5·F10·F11 快捷键/实时断点同步）+ sidecar 含确定性自动验证、taint 加深 + `tessera taint status|clear`、MCP 环境白名单（`pass_env`/`inherit_env`）、Windows lowbox 写沙箱（`__sandbox-exec`）、14 任务 A/B + 配对统计、tree-sitter + 可折叠 UI + Tea 图标）**：`release/Tessera_0.1.0_x64-setup.exe`（12,263,360 字节 / 11.70 MiB，SHA256 `ee46abb2…` 见 `release/SHA256SUMS.txt`，
  正式产物未签名；`scripts/sign-installer.ps1` 支持 `-PfxPath/-Thumbprint/-SelfSigned` 签名+校验，自签管道已实测）。安装包通过 `bundle.externalBin = ["binaries/tessera"]` 内置 CLI sidecar（安装为 `%LOCALAPPDATA%\Tessera\tessera.exe`，
  host 在 exe 同目录自动发现）。一键重建（需网络拉取 `@tauri-apps/cli` 与 NSIS）：
  `bash scripts/package-installer.sh`（源码见脚本：release CLI → 复制 `src-tauri/binaries/tessera-x86_64-pc-windows-gnu.exe`
  → `npx --yes @tauri-apps/cli@2.13.1 build --bundles nsis` → 拷贝到 `release/` 并写校验和）。
  注意 `scripts/env.sh` 会把 windres shim 目录转成 POSIX 路径加入 PATH（否则 MSYS 在冒号处拆坏 `C:/...` 条目，
  windres 找不到 `gcc`，资源编译失败）。已实测静默安装/启动（WebView2 页面加载）/静默卸载。
- 图标设计：**浅色圆角瓦片 + "Tea" 字母标记**（浅天蓝渐变 `#F8FCFF→#DAEDFF`、边框 `#BCDBFF`、字母 `#2F8BFF`、右上角薄荷绿 `#1FB6A6` 小圆点；不再使用深蓝/鲸鱼图案）。重新生成（需 Pillow）：
  `python scripts/make_icon.py src-tauri/icons`（写 `icon.ico`(16/32/48/128/256)、`32x32.png`、`128x128.png`、`128x128@2x.png`、`icon.png`；同时把 256px `icon.png` 复制到 `dist/icon.png` 作为 favicon；UI 内 `BrandMark` SVG 为同款 "Tea" 字母瓦片）。

## UI 重设计验证记录（2026-12-25，mock 模式 Playwright 1440×900，0 console error / 0 warning）

- `npm run typecheck`（`tsc --noEmit`，strict）0 error；`npm run build` 通过（`app-bundle.js` 451,388 B / 440.8 KiB minified，gzip 130,719 B）；`node --test` **45/45**（`orch-store` 5 + `host-search` 5 + `orca-ui` 6 + `collapse` 5）。
- 布局：初始 `#shell` 网格 52 / 252 / 800 / 336 px、高度 900 满屏；rail 6 个图标（chats/search/files/skills/plugins/settings）+ 底部 Mock 圆点 + "Tea" 瓦片；右栏折叠 `336 → 0 → 336`（`shell.right-closed`）；1440×900 初始 **288 DOM 节点 / JS heap 7.87 MB**；一轮 office 对话后 **411 节点 / 14.95 MB**；3 轮对话 + 1 个任务后 664 节点 / 12.19 MB。
- 聊天：点建议 chip 填入 composer → `#btn-send` 自动启动会话（Connected）→ 流式/Plan/Reasoning/工具卡（Read/Shell/Verify 三张 `ok`）→ 审批模态（5 按钮）→ `Allow once` → Verify 卡 `Verification passed · cargo test: ok (3 passed, 0 failed)`、Outcome `Turn finished verified`、Problems chip `▲ 1`；模态截图 `.playwright-mcp/ui-redesign/02-approval-modal.png`、完成态 `03-chat-finished.png`。
- 审批拒绝：输入反馈 `use python instead` → 按钮文本变 `Deny with feedback` → 点击后工具卡 `denied`、预览 `[approval: denied] (use python instead)`、助手回复含反馈、Outcome `no verification needed`。
- Problems：点击 `▲ 1` chip 打开右栏 Activity → Problems（`mock-lsp · round 1 · 1 file(s)`，行 `src/lib.rs:4:9 unused variable: seed`）→ 点行打开 `src/lib.rs`，CodeMirror 挂载（`.cm-editor`=1、18 行号、84 span、白色背景 `rgb(255,255,255)`、gutter `rgb(247,249,251)`），活动行 `let seed = 0;`、选中 `s`（line 4 col 8 0-based）→ 截图 `04-file-editor-problems.png`。
- 编辑器：`fill` 改动 → pill `modified` + Save 可用 → 点 Save → `saved` + toast `Saved src/lib.rs`；点击编辑器 + End + 键入 `x` → `modified` → `Ctrl+S` → `saved` + toast；切回 Chat 标签 `.cm-editor` 1→0 且 `TesseraEditor.isMounted()` false。
- Items / Tasks：Task 模式选 `Release notes brief` → 输入 prompt → 发送（未先连 chat 会话）→ 右栏 `In progress` 卡片 `1 to handle`、新任务行 `Awaiting approval`、composer 上方任务条 `Awaiting approval · <title>` + `0 running · 1 pending`、模态显示 `Task · <title>` 上下文（截图 `05-task-approval-modal.png`）→ `Allow once` → 任务条消失、任务行 `Done`、Materials 去重 `docs/notes.md`、toast；点击任务行进入 Task detail（prompt、meta `3 · 2`、`in 6.2k · out 236 · cache 41%`、summary、Report：files `docs/notes.md`、verification 3 行、risks 空、Steer 输入）——截图 `06-task-detail.png`；点 Report 文件 chip 打开 `docs/notes.md`（CM 挂载，`# Release notes`），Back 返回列表。
- Item 模态：`+` 新建（Title/Goal/Brief/Project）→ 卡片出现 + toast `Item created · Quarterly report`；点编辑按钮 → 模态预填 → 改标题保存 → `Item updated · Quarterly report v2`；再编辑 → Delete → 卡片消失 + `Item deleted` + 模态关闭。
- Search：rail Search → `indexed 7 files`；输入 `sample` → `3 matches in 2 files · scanned 4`，按文件分组（README.md 2、src/lib.rs 1），命中 `<mark>` 高亮；`fn add` 字面量 4 行；开 `.*` 后正则匹配 `fn add` 4 行（`pub fn add`、`fn adds`…）；正则 `fn\s+add` 同样 4 行；非法正则 `(` → `invalid regex … Unterminated group` 错误态；点击 `src/lib.rs` 行（line 1 col 5 1-based）→ 打开并选中 `S`（0-based col 4）。
- Quick Open：`Ctrl+P` 打开浮层并聚焦 `#quick-open-input`，列出 7 文件、`indexed 7 files`；输入 `lib` → 唯一结果 `src/lib.rs` 且 `lib` 字符高亮（截图 `07-quick-open.png`）；`Enter` 打开文件（CM 挂载，活动行首行）；`Ctrl+P` → `Esc` 关闭且不切文件；`Ctrl+Shift+F` 打开 Search 面板并聚焦 `#search-input`。
- Skills：4 卡片（commit-message Installed、code-review-checklist Bundled、docx-report Bundled、release-notes Project）；`Installed` 过滤 → 2 张；点 `docx-report` → 详情模态显示 `SKILL.md` 内容 → Install → `Installed` + toast `Installed skill · docx-report` → Remove → 回到 Install；关闭模态。截图 `08-skills.png`。
- Plugins：3 卡片（office-kit v0.2.0 Installed/Enabled、git-guard v0.1.3、mcp-bridge v0.1.0 by Community）；`Installed` 过滤 → 1 张；关闭 office-kit 开关 → `Disabled` + `data-plugin-enabled=false` → 再打开；git-guard 详情模态（manifest `# git-guard 0.1.3…`）→ Install → 详情内开关 → `Disabled` → Remove；截图 `09-plugins.png`。
- Settings sheet：Host / Trust & configuration / Effective config / Provider balance / Session 五块；`Trust workspace` → `trusted`；`Query balance` → mock 说明 + 按钮变 `Refresh balance`；关闭。截图 `10-settings.png`。
- Office / Explorer / Chats：Files 树展开 docs/decks/sheets → `docs/demo.docx`（4 段 + 1 表 + `Structure check passed`，CM=0，截图 `11-office-docx.png`）、`decks/roadmap.pptx`（2 页，首标题 Tessera Roadmap）、`sheets/budget.xlsx`（1 表 4 行 Budget）；Chats Fork `ses_demo_a1b2c3` → `ses_fork_24_1` + toast。
- 流式隔离实测（已连接状态下的第 3 轮 office turn，MutationObserver subtree/childList/characterData/attributes）：`#sidebar` **0**、`#right-panel` **0**、`#items-tab` **0**、`#chat-scroll` 111、`#statusbar` 11（仅 chat 内容与状态栏 usage/busy 更新）。

## React + TypeScript 重写（前一轮，历史记录）

原 `dist/js/app.js`（1046 行）+ `render.js`（714 行）的命令式全量 `innerHTML` 渲染已替换为 **React 19 + TypeScript**（strict）+ esbuild 单文件打包；纯逻辑模块（store/rpc-client/format/mock-transport/host-*）保持原样为 ESM，由 `src/logic.ts` 做类型化封装，`node --test` 继续直接导入它们（24/24）。

**状态与订阅**：单一外部 store（`{ app, ui }`；`app` 由原纯 reducer `reduce()` 折叠，`ui` 不可变更新 tabs/tree/files/options/面板等）；`useStore(selector, isEqual)` 用 `useSyncExternalStore` 做**按切片订阅** + 缓存比较，值未变时 React bail out。流式 `stream_delta` 只改 `app.stream` → 仅 `ChatView` 的 `StreamBubble` 重渲染；Explorer / Tabs / Settings / Problems 等订阅切片未变不重渲染；时间线条目 `TimelineRow`/`ToolCard`/`Markdown` 均 `React.memo`（流式期间 `items` 引用不变，不重算 Markdown）。实测一轮完整对话（27 events，含流式）期间 `#sidebar` 与 `#tabs` 的 DOM MutationObserver 计数均为 **0**，`#chat-scroll` 86 次变化仅发生在聊天区。

**内存/性能**：CodeMirror 仅在文件标签激活时挂载，切到 Agent/Office 标签或关闭标签即 `TesseraEditor.destroy()`（实测 `.cm-editor` DOM 数 1→0→1）；编辑器内容保存在非响应式 `drafts` Map，逐键输入仅在 dirty 翻转时更新 store（不触发整棵树重渲染）；textarea 回退用局部 state；底部 Events 仅渲染最近 300 条 + `.ev-row { content-visibility: auto; contain-intrinsic-size: auto 22px }` 跳过屏外布局/绘制；toast 自动消失定时器放在 `ToastItem` 内并在卸载时清理；全局键盘处理只注册一次（`App` 挂载）。实测（Chromium 1440×900，mock 模式）：初始 173 DOM 节点 / JS heap 14.6 MB；完整对话+审批后 236–388 节点 / heap 11.8–16.4 MB。Bundle 325,069 B（317.5 KiB）minified，gzip 98,715 B（~96 KiB，含 React 运行时）。

**功能对照**：流式聊天（文本/推理/工具卡/通知/Plan/Verify/Outcome/Working）、审批模态框（四种决定、Deny+反馈、rememberable=false 禁用 session/always）、Problems 面板（点击打开文件并由 CodeMirror `jumpTo` 定位到行/列，0-based col；textarea 回退路径保留）、Events/Output、状态栏（usage/缓存命中/Problems chip/panel 开关）、Explorer（展开/加载/刷新）、CodeMirror 6 编辑器（`Ctrl+S`/`Mod-s` 保存、dirty 点、保存 toast、未挂载回退 textarea）、Office 预览（docx/pptx/xlsx）、Sessions（Resume/Fork/Rewind + 输入 seq）、Settings（Host/Trust/Effective config/Balance/Session stop）、toast 自动消失、`Ctrl+Shift+M` 切换 Problems、浏览器 mock 模式（无 `__TAURI__` 自动启用）。

**Playwright mock 走查（0 console error / 0 warning）**：启动 session → 发 prompt → 流式（推理折叠/工具卡/Plan）→ 审批弹窗（Allow once 与 Deny+反馈各一轮）→ Verify 卡 / Outcome 卡 → Problems 面板（`mock-lsp · round 1 · 1 file(s)`，1 warning `src/lib.rs:4:9 unused variable: seed`）→ 点问题行打开 `src/lib.rs` 并定位第 4 行第 9 列（`cm-activeLine` = `let seed = 0;`，选中 `s`，18 行号 / 84 span / 9 色高亮）→ 在 CM 输入 → `modified` pill + dirty 点 + Save 可用 → Save 按钮与 `Ctrl+S` 保存（toast `Saved src/lib.rs`）→ 切 Agent 标签 CM 销毁、切回重挂载 → 打开 `README.md`、`docs/demo.docx`（4 段/1 表/检查通过）、`decks/roadmap.pptx`（2 页）、`sheets/budget.xlsx`（1 表 4 行）→ Sessions 面板 Fork（2→3 张卡 + toast）→ Settings（余额 mock 说明、Trust 切换、Stop session 回到开始表单）→ 关闭标签 / 底部面板开关 / `Ctrl+Shift+M`。`tsc --noEmit` 0 error；`node --test` 24/24；`npm run build` 通过；`bash scripts/build-host.sh` 通过（host 嵌入新 dist）。

## 测试

```bash
cd "d:/My agent/tessera/apps/desktop" && node --test          # 50 个测试：format / rpc-client / store / orch-store / host-search / orca-ui / collapse / debug
bash scripts/test-host.sh                                       # 14 个 host 测试（fs 越界/截断/预览/参数/二进制定位/search/skills/plugins/symbols/git_diff/sessions_search + debug 会话（fake adapter））
```

## 前一轮验证记录（React 重写时，2026-12-25）

- `node --test`：24/24 通过（含 mock 传输端到端：happy path、拒绝+反馈、取消、office_check、失败验证、
  同 transport 重启、resume 历史回填；以及 diagnostics/published → Problems 状态 reducer 测试）。
- 浏览器 mock 模式 Playwright 走查（1440×900，0 console error）：启动会话 → 流式输出 → 审批弹窗
  （Allow once / Allow for session；Deny + 反馈）→ 验证通过/失败结果卡 → docx/pptx/xlsx 预览 →
  编辑 README 并 `Ctrl+S` 保存 → Sessions Fork（2→3）与 Resume（回填历史）→ Settings 信任切换。
- Problems 面板走查（Phase 2 第二轮，浏览器 mock，0 console error）：正常任务后状态栏 `▲ 1`、Problems
  列出 `src/lib.rs:4:9 unused variable: seed [unused_variables]`（横幅 `mock-lsp · round 1 · 1 file(s)`），
  点击行打开 `src/lib.rs` 并聚焦选中第 4 行第 8 列（0-based col 8）；失败任务后状态栏 `✕ 1 · ▲ 1`，
  Problems 列出 `tests/demo.rs:5:21 mismatched types… [E0308]` + 警告，点击错误行打开 `tests/demo.rs`
  跳到第 5 行（`assert_eq!(add(1, "2"), 3);`），聊天区出现 `LSP diagnostics: 1 error(s)` 与
  `Verification failed` 通知。
- 原生 Tauri host 实测（WebView2 159，CDP 驱动真实窗口，0 异常）：启动 `tessera-desktop.exe` →
  Explorer 打开 `C:\tessera-demo\ws_ui` → Start session 真实拉起
  `tessera.exe rpc --cwd ... --provider mock --policy-mode workspace-write` → 两轮 prompt（第二轮
  为多轮续问，事件 seq 7→13）→ 打开真实 docx 显示段落与“Structure check passed” → 编辑 README
  并保存（磁盘内容已更新）→ Sessions 列表来自 `tessera sessions list --json`（13 events）→ Resume 拉起
  `--resume <同一 session id>` 进程并回填 2 条用户消息（同一 session id）→ Stop session 后
  `rpc_status.running = false`。
- 原生窗口内的 **审批弹窗** 未实测：mock provider 不产生工具调用，真实模型 A/B 需要 API key；
  审批往返已由 RPC 集成测试与浏览器 mock 走查覆盖。

## 已知限制（未做 / 后续）

- 前端是 **React 19 + TypeScript（strict）+ esbuild** 打包（`frontend-src/src/` → `dist/js/app-bundle.js`，esbuild 直出，未用 Vite dev server / HMR）+ **CodeMirror 6 编辑器**：`frontend-src/editor.js` 由 esbuild
  打包为 `dist/js/editor-bundle.js`（CodeMirror 6 state/view/commands、Rust/Python/C/C++/JS/TS/JSON/Markdown
  语法高亮与自动补全、搜索、折叠、历史、`Mod-s` 保存），`FileTab.tsx` 在文件标签激活时挂载（`window.TesseraEditor`），
  `jumpTo(line,col)` 供 Problems 面板跳转；未挂载时回退 `<textarea>`。Playwright mock 实测：打开 README.md / src/lib.rs
  有行号与语法高亮、输入置脏并保存、Problems 跳转定位到行列、`Ctrl+S` 保存，0 console error。
  纯逻辑模块（store/rpc-client/format/mock-transport/host-*）仍以 ESM 保留在 `dist/js/` 供 `node --test` 直接导入；无服务端渲染、无路由、无第三方状态库（~20 行自建外部 store）。
- 安装包**未做代码签名**（无可信证书；`scripts/sign-installer.ps1` 已提供 `-PfxPath/-Thumbprint/-SelfSigned` 签名+校验流程，`-SelfSigned` 仅用于验证管线，实测签名后 `Get-AuthenticodeSignature` 可见证书但链不受信任）；未在第二台干净机器做安装 smoke；跨平台（macOS/Linux）未构建。
- Office 为结构预览（段落/表格/幻灯片/网格 + 校验），无 LibreOffice 渲染；“渲染 PDF”未做。
- LSP 诊断已接入 kernel `diagnostics/published` 并在 Problems 面板展示；Rust 侧真实 rust-analyzer/pyright
  端到端测试已通过（`crates/tessera-lsp/tests/real_servers.rs`），但**原生桌面窗口内**连接真实语言服务器的走查未做——
  由 `tessera-fake-lsp` 端到端测试与浏览器 mock 的 `diagnostics/published` 覆盖；右侧面板 Terminal 标签已做（第十一轮，PowerShell/cmd 持久 shell + 轮询显示；UI 调整后从底栏移入右侧面板第三标签）；独立后台任务面板未做。
- 会话列表的“查看历史但不续跑”、多窗口、`set_policy_mode` 会话中切换未做（RPC v1 明确报错，UI 提示新建会话）。
- 图标资产（`src-tauri/icons/*`、`dist/icon.png`、NSIS 安装器/卸载器图标）已按 "Tea" 品牌重生成（`scripts/make_icon.py`）。
- Search / Skills / Plugins 的真实数据由 Tauri host 命令提供（`search_files/search_content/skills_*/plugins_*`、`search_symbols` 等）；安装版已通过 CDP 验证 `ws_set_root` + `search_symbols`（tree-sitter 精确符号），Skills/Plugins 安装/移除在真实安装版未逐一走查（浏览器 mock + fake-invoke 单测覆盖）；Skills/Plugins 的 Install 仅支持按名称（模态未提供 path/url 输入）；任务审批与 modal 并发多请求时仅显示队首（计数器提示 1 of N）；无终端面板。
- `fs_write` 为用户手动保存路径，不经过 agent 的 FileLedger；agent 下次编辑时会因指纹变化得到 `Changed` 提示。


## Orca 风格扩展（本轮新增，2026-12-25）

参考 `stablyai/orca` 的 diff review / workspace symbols / session search / parallel worktree 思路，在现有浅色主题上增量扩展（不重做设计）：

- **Changes（diff review，活动栏 `Changes` 图标）**：`ChangesView.tsx` 读取 `host.git_diff({ scope: "working"|"staged"|"branch", root? })`；分段切换 Working/Staged/Branch + 刷新；摘要 `N files · +A −D`；文件卡（状态徽标 M/A/D/R、路径、+/− 统计、折叠）；hunk 头 + 行号（old/new）+ 浅绿 add / 浅红 del 行；**点击任意行**弹出内联备注编辑器（Enter 添加、Shift+Enter 换行、Esc 取消）→ 生成 `ReviewNote{id, path, side, line, quote, body}`；顶部 `Review notes (N)` 面板可逐条删除 / Clear notes / **Send review notes to agent**（`formatReviewNotes` 生成 Markdown 列表，写入 composer 并切回 Chat + 聚焦，toast `Review notes added to composer`）；打开 Changes 时侧栏加宽到 468px 以便阅读 diff。空态（clean / 非 git 仓库 / 无 staged / 无 branch 变更）与错误态；hunk/行/备注卡片带 `content-visibility:auto`。Task 详情带 `worktree` 时点击 **View diff** → 以横幅 `worktree · <branch>` 显示该 worktree 的 diff（`root = worktree.path`），可关闭横幅回到工作区 diff。
- **Symbols**：`QuickOpen` 在 `@` 前缀或 `Ctrl+Shift+O` 下进入 symbol-only 模式（`host.search_symbols({query, limit})`，120ms 防抖）；普通 `Ctrl+P` 输入 ≥2 字符时同时显示 `Files` / `Symbols` 两个分组（`data-quick-symbol`，kind 徽标 fn/cls/str/enm/trt/cst/mod/h…），↑↓/Enter 打开文件并跳转 `path:line:col`。Search 侧栏新增 **Symbols** 标签页（≥2 字符，行点击跳转）。
- **Sessions 搜索**：Search 侧栏改为 `Files | Symbols | Sessions` 三标签；Sessions 调 `host.sessions_search({query, limit})`，命中行显示 `session_id · seq · kind 徽标(user/reply/tool)` + 高亮 snippet，点击调用 `resumeSessionHit` → `startSession({resume})` 继续该会话。
- **Task worktree（Orca Parallel Worktrees 前端）**：`Task` 新增 `isolate` / `worktree{path,branch,base_ref?}`；Task 详情显示 `worktree: <branch>` chip + 路径 + **View diff** + **Cleanup worktree**（RPC `task_cleanup` → 更新 task + toast；运行中任务不显示清理按钮）。
- **Composer `@` 文件引用**：输入 `@`（词首/空白后）弹出文件候选（`search_files`，120ms 防抖，↑↓/Enter/Tab 插入 `@path `、Esc 关闭；`onMouseDown` 选择不丢焦点；draft 被外部替换时自动关闭）；`tessera-focus-composer` 事件让 "Send review notes" 自动聚焦。
- **纯逻辑/协议**：`dist/js/format.js` 新增 `formatReviewNotes`；`rpc-client.js` 新增 `taskCleanup`/`taskDiff`，`taskDispatch` 透传 `isolate`；`host-tauri.js` 新增 `search_symbols` / `git_diff` / `sessions_search` invoke 包装；`host-browser.js` 提供演示数据（6 symbols、2 文件 working diff + 空 staged/branch、6 条 session hits、worktree diff）；`mock-transport.js` 种子任务带 worktree、dispatch 默认 `isolate:true` 生成 worktree、新增 `task_cleanup`（拒绝清理无 worktree/活跃任务，force 可强制）与 `task_diff`。
- **测试与走查**：`npm run typecheck` 0 error；`npm run build` → `app-bundle.js` 451,388 B / 440.8 KiB（gzip 130,719 B）；`node --test` **40/40**（新增 `tests/orca-ui.test.mjs` 6 个：formatReviewNotes、browser host symbols/diff/session search、tauri host invoke 名、mock 传输 worktree/cleanup/diff）；Playwright mock（1440×900，0 console error / 0 warning）：Changes 渲染 2 文件 `+6 −3` / 6 add + 3 del 行 → 行点击加 2 条备注 → 删除/计数徽标 → Send 写入 composer（Markdown 精确）→ 发送后 mock 对话完成（审批/verify/outcome）→ `@add` Quick Open 4 个 symbol → Enter 打开 `src/lib.rs` 第 3 行（activeLine 正确）→ `Ctrl+Shift+O` 符号模式 → 普通查询 `te` 同时出现 `FILES 3` / `SYMBOLS 4` 分组 → Search `Sessions` 标签 `verify` 命中 1 条 → Search `Symbols` 标签 `add` 4 条 → Task 详情 worktree chip + View diff（横幅 + 1 文件 `+1 −0`）→ Cleanup 成功 toast 且 chip 消失 → Staged 空态 "No staged changes." → composer `@li` 弹窗选择插入 `please check @src/lib.rs`（不误发送）。截图保存于 `d:\My agent\.playwright-mcp\orca-ui\`（`changes-diff.png`、`review-notes.png`、`quick-open-symbols.png`、`sessions-search.png`、`task-worktree.png`）。
- **已知局限**：请以父任务最终集成的 Tauri 侧命令为准（前端按约定调用 `search_symbols` / `git_diff` / `sessions_search`；未在真实 Tauri 窗口内走查，仅 mock + fake-invoke 单测）；Sessions 命中点击会重启 RPC 进程续跑（与 Chats 的 Resume 相同，无只读预览）；diff 仅展示文本 hunk（二进制/大文件由后端截断）；备注只保存在视图内存态（切换视图会保留，刷新页面丢失），未持久化到工作区；`@` 引用仅插入文件路径文本，不做上下文自动展开。

## 可折叠界面 + 首开比例适配（2026-12-26）

- **统一折叠状态**：`dist/js/collapse.js`（纯逻辑，node 测试）+ `frontend-src/src/collapse.ts`（`useCollapsed(id, defaultOpen)`，`useSyncExternalStore`，单一 localStorage key `tessera.ui.collapsed.v1`，只重渲染被切换的区域）；`CollapsibleSection`（`components/Collapsible.tsx`）提供 `aria-expanded` 的头部按钮 + 可点击 chevron，原生 `<button>` 支持 Enter/Space。
- **可折叠范围**：左侧栏（活动栏再次点击当前图标 / 头部 `‹` 按钮 / 任意 rail 图标重新展开 + `sidebar-closed` 网格列 0）；Workspace 输入行；Chats（带数量 badge）与 Files 树；右侧面板（点击 "My items" 标题或右上按钮折叠，持久化）；Items 分组 `In progress`/`Ended`、Item 卡片、Materials 子块；Task 详情 Prompt / Live output / Error / Summary / Report（Files / Verification / Risks）、Steer；Changes（diff 文件、每个 hunk、Review notes 列表）；Search（文件分组、Symbols/Sessions 结果区）；Activity（Problems / Events / Output）；Settings 四张卡片（Host / Trust / Balance / Session）。
- **首开比例与响应式**：`html/body/#root/.shell` 全视口填充（`100vw/100dvh`，无横向滚动）；网格改为 `52px var(--side-w) minmax(0,1fr) var(--right-w)` + 显式 `grid-column`（隐藏侧栏不会让主区错位）；首次打开无持久化偏好时，宽度 <1180px 右侧面板默认收起、<980px 侧栏默认收起（rail 保留，可随时展开）；窄屏下侧栏 232/212px、右栏 300/284px、Changes 侧栏 392/356px；持久化偏好优先于默认。
- **验证**：`npm run typecheck` 0 error；`npm run build` → `app-bundle.js` 440.8 KiB（gzip ~128 KB）；`node --test` **45/45**；Playwright mock（1440×900 / 1321×743 / 1100×700）0 console error/warning；1440×900 网格 52/252/800/336 铺满，1321×743 为 52/252/682/336 无溢出，1100×700 默认右栏收起、main 796px，展开后 484+312 无横向滚动；rail 再次点击/头部按钮折叠/展开侧栏、`sidebar-closed` 时 main 占满剩余宽度（1052px / 1388px）；Enter 键盘可切换折叠；刷新后折叠状态保留。截图 `.playwright-mcp/collapsible/{1440x900,1321x743,1100x700}.png`。
- 局限：折叠动画未做（即时切换）；Review notes / diff 文件折叠状态中 hunk 与 notes 持久化，diff 文件卡片本身保持组件内状态；`<980px` 宽度下仍是 rail + 主区（点击 rail 图标可展开 212px 侧栏，未做浮层覆盖）。

## Debug 面板（DAP，2026-12-26）

桌面端 Debug 面板：前端 `DebugView.tsx` + Tauri host 的 4 个调试命令（基于 `tessera-dap`，与 CLI `tessera debug` 同一套 DAP 客户端；第十一轮起为**多会话 + 条件断点 + 实时断点同步**），浏览器 mock 模式由 `host-browser.js` 的页内 DAP 状态机模拟同一契约。

### Host 命令（`src-tauri/src/main.rs`，`AppState.debug: tauri::async_runtime::Mutex<HostDebugRegistry>`：`sessions: Vec<HostDebugSession>` + `active` + `next_id`；每个会话缓存 `frames`/`locals`/`bp_paths`）

| 命令（`rename_all = "snake_case"`，`debug_state` 除外） | 参数 | 行为 / 返回 |
|---|---|---|
| `debug_launch` | `program: String, args?: Vec<String>, cwd?: Option<String>, adapter?: Option<String>, breakpoints?: Vec<{path, line}>, stop_on_entry?: Option<bool>` | 相对路径按工作区根解析（`program`、`cwd`、断点 path）；adapter 优先级：显式 `adapter`（`tessera_dap::split_command_line`）> `TESSERA_DAP_ADAPTER` > `tessera_dap::adapter_command(program)`（`.py` → `python -m debugpy.adapter`，`.rs/.c/.cpp…` → `lldb-dap`），否则报错 `no debug adapter configured for …`。先断开旧会话，再走 `DapClient::spawn → initialize("tessera", adapter_id, cwd) → launch_begin → 按文件分组 setBreakpoints → setExceptionBreakpoints([]) → configurationDone → finish_launch(1500ms) → wait_stopped(15s)`；停靠时 `describe_stop(…, 40)` 后把 `frames` 计数替换为完整帧数组 `[{id,name,path,line,column}]`，`frame` 为栈顶帧。返回 `{running, state, adapter, program, breakpoints: {verified, total, items: [{path, line, verified}]}, stopped?}`；程序在停靠前正常退出返回 `{running: false, state: "exited", …, exited: {detail, code}}`（会话仍保留为 exited，可直接 Stop 清除）。失败时 `disconnect(true)` 并清空 slot。`adapter` 字段为 id（`debugpy` / `lldb-dap` / `tessera-fake-dap` / `dap`）。 |
| `debug_action` | `action: String, expression?: Option<String>, frame_id?: Option<i64>, thread_id?: Option<i64>, timeout_ms?: Option<u64>` | `continue/next/step_in/step_out`（仅 stopped；向当前线程发 DAP 请求后 `wait_stopped(timeout_ms ?? 15000, clamp 100..120000)`）：停靠 → `{running: true, state: "stopped", stopped}` 并更新会话；退出 → `{running: false, state: "exited", exited: {detail, code}}`；超时 → `{running: true, state: "running", note}`；`pause` 仅 running 允许（否则 `already stopped`）；exited 后步进报错。`stack` → `{frames, thread_id}`；`locals` → `{locals, frame_id}`（Locals scope 或首个 scope，最多 200 项）；`eval` → `{expression, result}` 或 `{expression, error}`（adapter 求值错误内联返回）；`threads` → `{threads: [{id, name}]}`；`terminate` → `disconnect(true)` + 清空 slot → `{running: false}`；`status` → 同 `debug_state`。无会话（除 `status`）→ `Err("no active debug session")`。 |
| `debug_state` | `{}` | `{running, state, adapter, program, breakpoints, stopped, exited}`；无会话 `{running: false, state: "idle", adapter: null, program: null, breakpoints: {verified: 0, total: 0, items: []}, stopped: null, exited: null}`。 |

`src-tauri/Cargo.toml` 新增 `tessera-dap = { path = "../../../crates/tessera-dap" }`；`main.rs` 注册 4 个调试命令（`debug_launch`/`debug_action`/`debug_set_breakpoints`/`debug_state`；第十一轮共 39 个命令，含终端 5 个）。host 单测 `debug_session_commands_drive_fake_adapter` 用 `tessera_dap::fake_adapter_exe()`（找不到二进制时跳过并打印原因）：无会话错误、空 program / 未配置 adapter 校验、带断点 launch（adapter id、program、断点 verified、stopped frame/frames/locals）、eval `x+1`→`43` / `a*b`→`fake:a*b`、空表达式报错、`next`→line 4、`stack`/`locals`/`threads`、`status` 快照、stopped 时 `pause` 报错、`continue`→exited(code 0)、exited 后步进报错、`terminate` 清空 slot、`stop_on_entry` 无断点停在 entry（line 10）、重复 launch 替换旧会话。

### 前端（`DebugView.tsx` + `controller.ts` 的 debug 段 + `types.ts` / `store.ts` 的 `ui.debug`）

- 活动栏新增 `debug`（`DebugIcon` 小虫图标，位于 Files 与 Skills 之间；`SidebarPanel` 增加 `'debug'`，`VIEW_TITLES.debug = 'Debug'`，`.shell.panel-debug { --side-w: 340px; }`）。
- 状态全部在外部 store 的 `ui.debug`（跨文件标签切换 / 面板切换保留）：`session, running, status, adapter, program, breakpoints, stopped, exited, frames, locals, threads, selectedFrameId, busy, error, form{program,args,adapter,stop_on_entry}, watches, evalInput, log, lastProgram`。
- `controller` 新增：`debugSetForm / debugAddBreakpoint / debugAddBreakpointAtCursor / debugRemoveBreakpoint / debugClearBreakpoints / debugSetEvalInput / debugLaunch / debugContinue / debugNext / debugStepIn / debugStepOut / debugPause / debugStop / debugEvaluate / debugSelectFrame / debugRefreshState / debugPrefillProgram`。`setPanel('debug')` 与 `DebugView` 挂载时调用 `debugRefreshState()` 同步 host 会话（Tauri 下重开面板可恢复）并预填 Program。
- 断点输入解析与参数拆分在 `dist/js/debug-util.js`（`parseBreakpoint` 取最后一个冒号后的行号，兼容 `C:\...:7`；`splitArgs` 支持单/双引号与空引号参数；`debugStatusLabel` 生成 pill 文案）；`frontend-src/editor.js` 新增 `TesseraEditor.getCursor() -> {line, col}`（1-based），`Add at cursor` 在 CodeMirror 未挂载时回退到 `#editor-textarea` 的 `selectionStart` 行号。
- 自动跳转：launch / 步进 / continue 停靠后调用 `openProblem(frame.path, frame.line, column-1)` 打开文件并定位；点击 Call Stack 帧同样打开定位并发 `locals(frame_id)` 刷新 Variables。
- Tauri 命令参数用 `snake_case`（`stop_on_entry` / `frame_id` / `thread_id` / `timeout_ms`），`host-tauri.js` 对 `debug_launch` / `debug_action` 走 `definedArgs` 剔除 `undefined`，`debug_state` 直接 `invoke('debug_state', {})`。

### 浏览器 mock（`host-browser.js`）

- `examples/demo.py`（7 行：`def add(a, b)` / `total = a + b` / `return total` / 空行 / `def main()` / `x = add(2, 3)` / `print(x)`）加入虚拟工作区。
- `debug_launch`：校验 program；断点 `verified = path === program || path in files`；有已验证断点停在第一条（`add`，reason `breakpoint`），否则 `stop_on_entry` 停第 1 行（reason `entry`），否则直接 `exited`（code 0）；调用栈在 `add` 段为 `[add(id 2, 当前行), main(id 1, 6)]`，`main` 段为 `[main(id 1, 当前行)]`；locals：`a=2, b=3`（line ≥ 3 追加 `total=5`），main 帧 `x=5`。
- `debug_action`：`next`/`step_in` 行 +1（`step_in` 在 line 6 进入 `add` 第 1 行）；`step_out` 从 `add` 跳到 `main` 第 6 行；越过第 7 行或 `continue` → `exited(code 0)`；`eval`：`a*b` → `6`，已知局部变量 → 其值，否则 `mock:<expr>`；`stack`/`locals`/`threads`/`terminate`/`status` 与 host 返回同形；`eval` 空表达式、无会话、exited 后步进、`pause` 在 stopped 时报错与 host 一致。

### 验证（2026-12-26）

- 前端：`npm run typecheck`（strict）0 error；`npm run build` → `app-bundle.js` **479,023 B / 467.8 KiB**，gzip **137,820 B（134.6 KiB）**；`editor-bundle.js` 839,972 B（含 `getCursor`）。
- Node：`node --test` **50/50**（新增 `tests/debug.test.mjs` 5 个：debug-util 纯函数与状态文案；mock launch 停靠/帧/locals/断点 verified/unverified、stop_on_entry、直接退出；mock step 序列、step_out/step_in、stack/locals/eval/threads、步进至退出；mock continue/exited/status/terminate、重复 launch、未知 action；tauri bridge 的 `debug_state`/`debug_launch`/`debug_action` invoke 名称与参数、剔除 `undefined`）。
- Host：`bash scripts/test-host.sh` **14/14** 通过（原 13 + `debug_session_commands_drive_fake_adapter`，使用 `C:/tessera-target/debug/tessera-fake-dap.exe`）。
- Playwright mock 走查（`python -m http.server 4173 --directory dist`，1440×900，**0 console error / 0 warning**）：点 rail Debug → 侧栏 340px、标题 `Debug`、pill `Idle` → Program 填 `examples/demo.py` → 断点输入 `examples/demo.py:3` 回车（0/1，○）→ Launch → pill `Paused at add · examples/demo.py:3`、adapter `mock-dap`、断点 ● verified（1/1）、Call Stack `add:3`（active）+ `main:6`、Variables `a=2 / b=3 / total=5`、编辑器自动打开 `examples/demo.py` 并高亮第 3 行 → Next → pill `Paused at add · examples/demo.py:4`、Debugger badge `step`、编辑器跳到第 4 行 → Evaluate 输入 `a*b` 回车 → Watch `a*b → 6` → 点 Call Stack `main` 帧 → 编辑器跳到第 6 行（`x = add(2, 3)`）、Variables 变为 `x=5`、active 帧 `main` → 点回 `add` 帧恢复 → 展开 Output 见 5 条日志（Launch / Paused breakpoint / ▶ next / Paused step / eval）并折叠 → Continue → pill `Exited (0)`、提示 `Program exited (code 0) — program exited with code 0`、帧/变量清空、步进与 Evaluate 禁用、Stop 可用 → Stop → pill `Idle`、`No active session`、Stop 禁用 → 编辑器 `jumpTo(6, 8)` 后点 **Add at cursor** → 新增 `examples/demo.py:4`（○，toast `Breakpoint added at examples/demo.py:4`）→ 删除该断点。截图：`d:\My agent\.playwright-mcp\debug-ui\debug-panel.png`（暂停状态：Launch / Breakpoints 1/1 / Debugger / Call Stack / Variables / Evaluate Watch + 编辑器 `examples/demo.py` 第 4 行高亮）。

### 局限

- 真实 Tauri 窗口走查：**安装版 CDP 已用真实 debugpy 走通 host 命令链**（`debug_launch(demo.py, break line 2)` → 断点 verified、locals a=2/b=3、`eval a+b=5`、`next`→line 3 total=5、`continue`→exited 0；点 rail Debug 面板渲染全部段，截图 `installed-debug-panel.png`），但面板按钮的**鼠标点击交互**只在浏览器 mock 走查；`lldb-dap` 在 WSL 经 `tessera-dap` 集成测试 + `debug_program` 实测，未在桌面端走查；真实 adapter 下 `pause`、超时转 `running` 未在桌面端实测。
- 第十一轮起支持**多会话**（`dbg_1`、`dbg_2`…，Launch 追加新会话不替换旧会话；chip 切换/关闭；终止活动会话后自动切到最近剩余会话）；断点支持条件（DAP `condition`，最长 500 字符单行），未做列断点/hitCondition/logpoint；变量仅 Locals（或首个）scope 的平铺值，不展开结构化子变量（`variablesReference` 子级未递归）；`eval` 固定 `repl` 上下文。
- 会话存在时 UI 断点的增删/条件修改会实时同步到活动会话（`debug_set_breakpoints`：按路径分组重发 `setBreakpoints`（含条件），不再使用的旧文件发送空列表清除）；运行/停止/已退出状态都可同步（adapter 是否立即生效取决于适配器）。`verified` 标记按 `path + line` 合并，切换文件相对/绝对写法可能匹配不上（UI 始终发送输入原文；选择会话时响应中不存在的断点显示为待定 ○）。
- mock 的 DAP 只针对 `examples/demo.py` 的 7 行程序建模（其它程序路径仍可用，但步进行为相同）；mock 没有异步 `running` 状态（`pause` 在 stopped 时报错），`exited` 后需 Stop 或重新 Launch。
- 调试会话是 host 进程内的全局状态，不随工作区切换自动清理；关闭窗口时会话随进程结束（`DapClient` Drop 会 kill adapter 子进程）。
- 编辑器 gutter 断点（点击切换 ●；`verified === false` 橙色、停在行 ▶）、停靠行高亮（`.cm-stopped-line`）与 F5（继续/启动）/Shift+F5（停止）/F10（下一步）/F11（步入）/Shift+F11（步出）已做（CodeMirror 聚焦或输入框聚焦均生效；设置弹层打开时不触发）；`<textarea>` 回退无 gutter；未做监视表达式持久化/条件断点输入历史。

## Terminal 面板（第十一轮，2026-12-26）

- **形态**：`TerminalPanel.tsx` 是**右侧面板的第三个标签**（`RightPanel.tsx`：`Items | Activity | Terminal`；`ui.rightTab` 含 `'terminal'`；终端标签激活时 `.shell.right-terminal` 令 `--right-w: 380px`，`max-width:1180px` → 316px、`960px` → 280px；右栏标题显示 `Terminal`、隐藏刷新/新建 Item 按钮，运行中标签带绿点 `.rp-term-dot`；不再放在聊天框正下方的底栏，初版 236px 底栏已移除）。状态栏 `terminal ▾/▴` 开关（仅当右栏打开 + 处于 terminal 标签 + `ui.terminal.open` 时高亮，运行中带绿点），快捷键 **Ctrl+`** 同开关；`setRightTab('terminal')`/`terminalOpen()`/`terminalToggle()`/`terminalClose()`/`setRightOpen()`/`setActivityTab()`/`toggleProblems()`/`openTask()` 统一维护 `rightOpen/rightTab/terminal.open`——切到 Items/Activity 或关闭只隐藏视图，host shell 进程继续运行，切回不重启。面板头部（右栏标题之下）有 shell 选择（PowerShell / Command Prompt）、cwd、运行状态、清空、停止/重启、关闭按钮。
- **Host（`src-tauri/src/main.rs`，`AppState.terminal: Arc<HostTerminal>`）**：持久 shell 子进程（stdin/stdout/stderr 管道；PowerShell 默认 `-NoLogo -NoProfile -Command "[Console]::OutputEncoding=UTF8; $Input | ForEach-Object { Invoke-Expression $_ }"`（变量跨行持久、UTF-8 输出），cmd 为 `cmd.exe /D /Q` 并自动写 `chcp 65001>nul`；`CREATE_NO_WINDOW`；cwd=工作区根或 `cwd` 参数解析后的目录）。命令：`terminal_start(shell?, cwd?) -> state`、`terminal_write(data) -> state`、`terminal_state() -> state`、`terminal_stop() -> state`、`terminal_clear() -> state`；状态 `{running, id, shell, cwd, output, seq, exit_code}`；输出缓存保留尾部 ≤200,000 字符；`id` 每次启动自增、`seq` 每输出 chunk 自增；读取线程 + `try_wait` 轮询 waiter + 代际守卫（防旧进程迟到输出混入新会话）；非 Windows 返回 `terminal is only supported on Windows`。
- **前端**：`ui.terminal`（open/running/id/shell/cwd/output/seq/exitCode/starting/error/input/history/histIndex）；面板打开时每 250 ms 轮询 `terminal_state`（以 host 缓冲为准，重开面板/刷新 webview 不丢输出；打开前先同步 host 状态，已有运行中 shell 不会被重启）；输入框 Enter 发送 `line + "\r\n"`（shell 未运行时先自动 `terminal_start`），↑/↓ 历史（最多 60 条）；输出渲染前 `sanitizeTerminalText`（CRLF→LF、去孤立 CR）+ `tailTerminalOutput` 只渲染最后 60,000 字符；纯函数在 `dist/js/terminal-util.js`（`tests/terminal.test.mjs` 覆盖）。
- **浏览器 mock**：`host-browser.js` 的 `terminal_*` 模拟持久 shell（`echo`/`pwd`/`clear`/`exit N` 等，回显 `> cmd`）。
- **局限**：**不是 PTY**（无 xterm.js/ANSI 颜色、全屏 TUI、Ctrl+C 信号、resize）——行式 stdin/stdout 管道，交互式全屏程序不可用；终端以宿主用户身份直接运行（不经 harness 策略/沙箱，等同于用户自己的终端）；PowerShell 输出中文路径在个别情况下可能乱码（PowerShell 自身编码行为）；关闭面板不停止 shell（host 退出/窗口关闭时停止）；仅 Windows host 可用；轮询 250ms 而非流式事件。

## Debug 面板增强（第十一轮，2026-12-26）

- **多会话**：host `HostDebugRegistry`（`dbg_N` 会话列表 + active，每会话缓存 frames/locals/条件化 breakpoints/bp_paths）；Launch/F5 追加新会话并设为活动（不再替换旧会话）；DebugView 顶部会话 chip 行（`● demo.py stopped ×`；活动高亮，点击切换即 `debug_action{action:"select",session_id}`，× 或 `terminate` 终止；终止活动会话后客户端自动显示最近剩余会话，全部关闭回到 Idle）。
- **条件断点**：`tessera-dap` 新增 `BreakpointSpec{line, condition}` + `DapClient::set_breakpoints_specs`（条件 trim/折行/≤500 字符，空条件不发 `condition` 键；旧 `set_breakpoints` 委托）；`debug_launch` 断点输入 `{path,line,condition?}`；Debug 面板断点行显示 `if <cond>` 徽标与编辑按钮（内联输入 + Save/Cancel，Esc 取消；清空即无条件），`debugSetBreakpointCondition` 立即同步。
- **实时断点同步**：`debug_set_breakpoints({breakpoints, session_id?})` → `debug_set_breakpoints_impl` 对活动（或指定）会话先对不再使用的旧路径发空断点清除，再按路径分组重发（含条件）并更新 verified；UI 增删断点/清空/条件修改（以及 Add at cursor）后自动调用（失败只记日志 warn，不弹错）。
- **编辑器 gutter 断点 + 停靠行**：`editor.js` 新增 `breakpointGutter`（CodeMirror gutter；`lineMarkerChange` 依赖 `debugMarksField`）+ `setDebugMarks({breakpoints:[{line,verified,condition}], stoppedLine})`；点击 gutter → `onToggleBreakpoint(line)` → `controller.debugToggleBreakpointAtLine(path,line)`（存在则移除，否则添加）；`FileTab.tsx` 监听 `ui.debug.breakpoints/stopped/status` 更新当前文件标记（`breakpointLinesForFile` + `sourcePathMatches` 兼容适配器绝对路径）；停靠行高亮 `.cm-stopped-line`，gutter 显示 ▶；断点 ● 红色（`verified === false` 橙色）。
- **快捷键**（`App.tsx` 全局 keydown + 纯函数 `debugShortcutAction(evt, dbg)`）：**F5** 暂停时 Continue、否则 Launch（idle/exited/无会话）；**Shift+F5** 终止活动会话；**F10** Next；**F11** Step In；**Shift+F11** Step Out；**Ctrl+`** 开关终端。CodeMirror/输入框聚焦时同样生效（设置弹层打开时不触发）；未命中时也阻止 F5/F10/F11 的浏览器默认行为。
- **帧路径清理**：`debug_frame_json` 剥离 debugpy 的 `\\?\` 前缀（pill/打开文件/停靠行匹配都受益）。
- **测试**：`tests/debug.test.mjs` +3（条件/列表操作/路径匹配/快捷键、多会话 mock（条件下发/select 恢复 frames+locals/实时 set_breakpoints/terminate 回退）、tauri bridge 转发）；host 16/16（新增 `debug_multi_session_conditions_and_live_breakpoints`）；`tessera-dap` 3 lib + 7 集成（新增 `fake_adapter_set_breakpoints_specs_sends_conditions`，fake adapter `evaluate("__tessera_last_set_breakpoints")` 回显原始请求）。

### 安装版冒烟（第九轮安装包 `Tessera_0.1.0_x64-setup.exe`，2026-12-26）

- 静默安装后 CDP：页面标题 `Tessera`、窗口 `1322×744`（86% 显示器居中）、237 DOM 节点；点 rail `Debug` 后面板 353 节点、10 个 `aria-expanded`，文本含 Program/Arguments/Adapter/Stop on entry/Launch/Stop/Breakpoints/Add at cursor/Continue/Next/Step In/Step Out/Pause/Call Stack/Variables/Evaluate·Watch/Output（状态 pill `Exited (0) · debugpy`）。
- `window.__TAURI__.core.invoke` 实测：`ws_set_root` → `search_symbols("Greeter")` 返回 `Greeter` class（col 7, line 1）且 docstring/字符串中的 `def fake_*` 未索引，`search_symbols("add")` 返回 2 个 function；`debug_launch` + `debug_action` 真实 debugpy 链路（见上）；`uninstall.exe /S` 清除安装目录与注册表项。
- 截图：`d:\My agent\.playwright-mcp\debug-ui\installed-debug-panel.png`（浅色 Debug 面板 + 空态 "Program exited (code 0)" + Tea 图标 + My items 右栏）。

### 安装版冒烟（第十轮安装包 `Tessera_0.1.0_x64-setup.exe`，2026-12-26 13:33）

- 安装包 12,137,588 字节 / 11.58 MiB，SHA256 `6ccf05ba5680d56110ba03df39dbf1cd17781c869df78739bc3c947061aad546`（`release/SHA256SUMS.txt`）；静默安装 → `%LOCALAPPDATA%\Tessera`：`tessera-desktop.exe` 37,707,539 B、`tessera.exe`（sidecar）34,490,454 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B。
- CDP 启动：标题 `Tessera`、窗口 `1322×744`、237 DOM 节点、10 个 rail 按钮、0 console error（本轮 UI 无改动；Debug 面板/tree-sitter/debugpy 链路见第九轮冒烟）。
- 安装版 sidecar 新能力：`tessera.exe taint --help`（`status`/`clear`）；`ab --provider mock --json` → 28 arms / `paired.pairs=14` / `both_fail=14`；`tessera.exe __sandbox-exec --workspace <ws> --tmp <dir> --cmdline-hex <hex>` 低完整性写沙箱实测（工作区内写成功、写工作区外被拒并 stderr `拒绝访问`，纯越界写 exit 1）。
- 卸载：需先关闭桌面进程并确保没有其它同名 `tessera.exe` 进程在运行（例如正在跑的 A/B；否则卸载器报 `Insufficient permissions to close Tessera`，实测结束后重试成功）→ 安装目录与 `HKCU\...\Uninstall\Tessera` 清除，`uninstall.exe` 自身偶发残留需手动删。

### 安装版冒烟（第十一轮安装包 `Tessera_0.1.0_x64-setup.exe`，2026-12-26 14:03）

- 安装包 12,193,032 字节 / 11.63 MiB，SHA256 `80395dc52bd07728a5191770336f59531514587694d033dd369af0fcb17eebb5`（`release/SHA256SUMS.txt`）；静默安装 → `%LOCALAPPDATA%\Tessera`：`tessera-desktop.exe` 37,820,003 B、`tessera.exe`（sidecar）34,499,910 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B。
- CDP 启动（1322×744 / 238 DOM 节点 / 0 console error）实测真实 host 与真实 debugpy：
  - 终端：`ws_set_root` 临时工作区 → `terminal_start(powershell)` + `terminal_write("Write-Output installed-term-r11")` 输出到达 → 点状态栏 `terminal ▴` 打开底栏面板显示既有输出 → 在面板输入框经 UI 输入 `Write-Output typed-installed` 回车 → 输出出现 `typed-installed`（PowerShell 持久会话；`term-$x` 变量跨行已在 host 测试验证）。
  - 调试：`debug_launch` 两次（`demo.py:2` 条件 `a > 1` → `dbg_1` stopped `add:2`；`demo.py:4` → `dbg_2` stopped `add:3`）→ Debug rail 显示两个会话 chip（`dbg_1:false` / `dbg_2:true`）与 Call Stack `add:3, main:7, <module>:10`；点 `dbg_1` chip 切回 → `add:2, main:7, <module>:10`，pill `Paused at add · C:\...\demo.py:2`（debugpy 的 `\\?\` 前缀已剥离）；关闭 `dbg_1` chip → `dbg_2` 成为活动并恢复 `add:3`；Stop → idle；终端 Stop → exited。
- 截图：`d:\My agent\.playwright-mcp\round11\installed-terminal-debug.png`（浅色 Debug 面板 + 会话 chip + Call Stack + 底栏 Terminal PowerShell Running 输出 `installed-term-r11` / `typed-installed` + 状态栏 `● terminal ▾` + toast `Debug session dbg_1 terminated`）。
- 卸载：关闭桌面进程后 `uninstall.exe /S` 成功（exit 0），安装目录与 `HKCU\...\Uninstall\Tessera` 清除（`uninstall.exe` 自身残留手动删除）。

### UI 调整（第十一轮后，2026-12-26 14:15）

- **终端移至右侧面板**：用户反馈底栏在聊天框正下方占位置、不好看 → `TerminalPanel.tsx` 从 `.main` 底栏移入 `RightPanel.tsx` 第三标签（`Items | Activity | Terminal`），`types.ts` `rightTab: 'items' | 'activity' | 'terminal'`；终端激活时 `.shell.right-terminal` `--right-w: 440px`（`<1180px` 360px、`<960px` 320px）；右栏标题 `Terminal`；`controller.ts` 各面板切换函数统一收起 `ui.terminal.open` 但保留 host 进程；`dist/styles.css` 末尾追加覆盖样式（右栏内 `.terminal-panel` 撑满、去边框/圆角、`.term-head` 紧凑布局）；`App.tsx` 移除底栏 `<TerminalPanel />`，`StatusBar.tsx` 用 `terminalActive = rightOpen && rightTab === 'terminal' && terminalOpen` 决定高亮。
- **Skills 图标**：`icons.tsx` 新增学士帽 `SkillsIcon`（18px stroke：帽檐菱形 + 帽身 + 流苏）；活动栏 `skills` 与 Skills/Plugins 目录的技能卡（`Catalog.tsx`）由拼图块 `PuzzleIcon` 换为 `SkillsIcon`；Plugins 保持插头 `PlugIcon`。
- **验证**：`npm run typecheck` 0 error；`npm run build` → `app-bundle.js` 499,523 B / gzip 143,300 B、`editor-bundle.js` 842,376 B；`node --test` 55/55；`bash scripts/test-host.sh` 16/16；Playwright mock（`http.server 4173`）：终端位于 `#right-panel` 内（不在 `.content`）、宽 440px、标签 `items/activity/terminal*`、mock `echo right-panel-term` 输出、切 Items 隐藏后切回输出保留、Ctrl+` 隐藏回落 items / 再按恢复、Debug rail 正常、Skills rail SVG 为学士帽三路径；截图 `d:\My agent\.playwright-mcp\round11\right-panel-terminal.png`。

### 安装版冒烟（第十一轮 UI 调整安装包 `Tessera_0.1.0_x64-setup.exe`，2026-12-26 14:15）

- 安装包 12,194,035 字节 / 11.63 MiB，SHA256 `a5b448af71ff93f64bb4cac29651369819de7f66c7aec553a7d3ebee92b62e23`（`release/SHA256SUMS.txt`）；静默安装 → `%LOCALAPPDATA%\Tessera`：`tessera-desktop.exe` 37,819,929 B、`tessera.exe`（sidecar）34,499,910 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B。
- CDP 实测：标题 `Tessera`、`window.__TAURI__` 可用、rail 按钮 chats/search/changes/files/debug/skills/plugins/settings 齐全、Skills rail SVG 三路径为学士帽（`M2.5 9.2 12 4.5l9.5 4.7L12 13.9 2.5 9.2z` 等）；`ws_set_root` → `D:\My agent\tessera`；点状态栏 `terminal ▴` → `#terminal-panel` 在 `#right-panel` 内（`.content` 内无终端）、右栏宽 440px、面板高 660px、标签 `items/activity/terminal*`、右栏标题 `Terminal`、真实 PowerShell 自动启动 `running`（cwd `D:\My agent\tessera`）→ UI 输入 `echo right-panel-term-$((6*7))` → 输出 `right-panel-term-42`；切 Items → 面板卸载、active `items`；切回 Terminal → 输出保留、`terminal_state.id` 仍为 1（未重启）；Ctrl+` → 面板移除、active 回 `items`、`.shell` 去掉 `right-terminal`；再按 Ctrl+` → 面板恢复、输出保留、同一进程 id=1。
- 截图：`d:\My agent\.playwright-mcp\round11\installed-right-terminal.png`（右侧面板标题 Terminal + 三标签 + PowerShell Running 输出 `right-panel-term-42` + 状态栏 `● terminal ▾` + 左栏学士帽 Skills 图标 + 中间聊天区完整无底栏遮挡）。
- 卸载：关闭 `tessera-desktop.exe` 后 `uninstall.exe /S` 成功（exit 0），安装目录清除（`uninstall.exe` 自身残留手动删除）。

### 窄侧栏（2026-12-26 14:27）

- **宽度**（`dist/styles.css`，用户反馈左右面板展开后太宽）：`--side-w` 252px → **212px**，`--right-w` 336px → **280px**；终端标签 `.shell.right-terminal` 440px → **380px**；Debug `.shell.panel-debug` 340px → **312px**；Changes `.shell.panel-changes` 468px → **400px**。响应式：`≤1180px` 右 258px（终端 316px）；`≤1080px` 左 200px、右 250px、Changes 348px、Debug 288px；`≤960px` 左 188px、右 236px、Changes 312px、终端 280px、Debug 268px（`panel-debug` 规则在文件后部，追加的窄屏覆盖在其后同特异性生效）。
- **适配**：chat 卡片 Fork/Rewind 行（`.branch-box`）输入框改弹性 `flex: 1 1 34px; min-width: 30px; width: auto`、按钮 `padding: 0 6px`，使 212px 下 `24 [seq] Fork Rewind` 仍在一行；`≤1080px` 允许 `flex-wrap: wrap` 兜底；`.activity-tabs` 加 `flex-wrap: wrap`、`.atab` `white-space: nowrap`（避免窄右栏下 Problems/Events/Output 溢出）。
- **验证**：Playwright mock 在 1440×900 / 1280×800 / 1100×760 / 1024×720 / 900×700 下逐个切换 7 个左侧面板与 3 个右侧标签，`#sidebar` / `#right-panel` 内 0 溢出元素、页面无横向滚动；1440 下左 212 / 中 896（原 800）/ 右 280。截图 `d:\My agent\.playwright-mcp\round11\after-narrow-default.png`。
- **安装版冒烟（重建安装包 `Tessera_0.1.0_x64-setup.exe`，2026-12-26 14:27）**：12,192,412 字节 / 11.63 MiB，SHA256 `43c26dc754cd8606f93da2b2fc7d57e4fc6ca202e663865fbc94ff1b46b5e1a5`（`release/SHA256SUMS.txt`）；安装后 `tessera-desktop.exe` 37,820,515 B、`tessera.exe` 34,499,910 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B；CDP（1322×744）：Chats 左栏 212px、右栏 My items 280px、终端标签激活时 380px 且 `#terminal-panel` 仍在 `#right-panel` 内、`docOverflow=false`、面板内 0 溢出；终端在无工作区时显示 `idle`（新安装无 root，提示 press ▶ to start，符合预期）；截图 `d:\My agent\.playwright-mcp\round11\installed-narrow.png`；关闭进程后 `uninstall.exe /S` exit 0，安装目录清除（残留 `uninstall.exe` 手动删除）。

## 多语言 UI（i18n，2026-12-26 14:53）

- **核心（`frontend-src/src/i18n.ts`）**：`Lang = 'en' | 'zh' | 'ja' | 'ko' | 'ru' | 'fr' | 'de'`；`LANGS`（code/label/short/htmlLang：简体中文/English/日本語/한국어/Русский/Français/Deutsch）；英文原文即 key，`t(key, vars?)` 替换 `{name}` 占位符，缺失键回退英文；`tp(n, one, many)` 处理单复数；`getLang()/setLang()/cycleLang()`，持久化 `localStorage['tessera.ui.lang.v1']`，默认按 `navigator.language` 前缀匹配（否则 en），同步 `document.documentElement.lang`；`main.tsx` 用 `useSyncExternalStore(subscribeLang, getLang)` + `<App key={lang}>` 在切换语言时整体重挂载，因此组件无需逐个订阅。
- **词典**：`i18n-zh.ts`、`i18n-ja.ts`、`i18n-ko.ts`、`i18n-ru.ts`、`i18n-fr.ts`、`i18n-de.ts` 各 **678 键**（共 4,068 条翻译）；采用中英混合风格：产品/技术名词保留英文（Tessera、Item/Items、Task、Terminal、Debug、Skills、Plugins、Activity、Inbox、Materials、Changes、SKILL.md、MCP、DAP、diff、hunk、worktree、adapter、verifier、planner、session、seq、mock、sidecar、host、hooks、PowerShell、Command Prompt），动作与说明本地化；片段键保留首尾空格与标点；placeholder 多重集与 key 完全一致。
- **接入**：全部 17 个组件 + `util.ts`（`fmtRelative`、`policyLabel`、`taskStatusMeta`、新 `localizeStatus/localizeDebugStatus/localizeTerminalStatus`）+ `controller.ts`（约 60 条 toast）+ `main.tsx` 未处理异常提示；`dist/js/*.js` 纯逻辑模块保持英文（`node --test` 不变）。
- **切换入口**：Settings 首卡 `Language / 语言` 7 个按钮（`data-action="set-lang-zh|en|ja|ko|ru|fr|de"`、`aria-pressed`、激活 `.primary`）；状态栏按钮 `.sb-lang`（`data-action="toggle-lang"`、`data-lang`，显示 中文/EN/日本語/한국어/RU/FR/DE，点击按 `LANGS` 顺序循环）。
- **验证**：类型检查 0 error；`app-bundle.js` 832,562 B（813.0 KiB）/ gzip 225,773 B；`node --test` 55/55；词典校验脚本（TS transpile 后求值）：6 份词典均 678 键、键集一致、0 空值、placeholder 全匹配（与英文相同的键数 zh 49 / ja 50 / ko 57 / ru 50 / fr 67 / de 74，均为品牌/技术标识）；Playwright 在 1280×800 逐一切换 7 语言（Settings 按钮）：`document.documentElement.lang`、localStorage、顶栏标题、右栏标题、rail title/tooltip 全部切换，顶栏/状态栏/左右栏 0 溢出、无横向滚动、无残留 `{placeholder}`、0 console error；截图 `.playwright-mcp/round11/i18n-home-<lang>.png`（7 张）、`i18n-zh-home/skills/debug/terminal.png`、`i18n-settings.png`。
- **安装版冒烟（重建安装包 12,245,221 B / 11.68 MiB，SHA256 `81509ac660fef5b1312adab39d0cbfb54b1f1846812fc397a784fa0c070d19a2`，2026-12-26 14:53）**：安装后 `tessera-desktop.exe` 37,871,882 B、`tessera.exe` 34,499,910 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B；CDP：全新安装（无 localStorage）`navigator.language zh-CN` → 默认中文（`新建对话`/`我的 Items`/`对话`），状态栏 `.sb-lang` 循环 中文→EN→日本語→한국어（html lang 与 localStorage 同步），Settings 选 Deutsch 生效（`Einstellungen`、按钮 `Deutsch*`），再点状态栏回绕到 中文；截图 `.playwright-mcp/round11/installed-i18n.png`；卸载 exit 0，目录清除（残留 uninstall.exe 手动删）。
- **局限**：手工词典（非机器翻译服务）；host/mock 数据字符串（会话标题/摘要/配置值/路径）不翻译；时间/数字格式跟随浏览器 locale 而非 UI 语言；审批提示写入的 `document.title` 仍为英文。

## UI 重设计（第十二轮，2026-12-26 15:15）

依据用户反馈（Goose 式左栏紧凑会话记录 + 右键 Fork/Rewind、右栏大片空白默认收起、工作区放聊天框可点击切换、终端可「编辑器中打开」或「侧边栏右下角一小块」、token/缓存/速度/余额/费用小状态栏分布在聊天框与每条回答下、多子代理/多任务可点击查看）完成：

- **左栏（`Sidebar.tsx`）**：`SessionsPanel` 重写为紧凑单行列表（状态点 + 标题 + `outcome · events · 时间`），点击恢复/聚焦当前会话；悬停 `⋯` 或右键弹 `#session-menu`（恢复 / Fork… / Rewind… / 复制 session id），Fork/Rewind 弹 `#branch-dialog`（seq 输入，默认 `last_seq`）；工作区折叠段默认收起；`side-head` 增加刷新按钮。活动栏新增 `prompts`（`PromptIcon`），`Prompts.tsx` 面板：localStorage `tessera.ui.prompts.v1`（默认 3 条模板），搜索/新增/编辑/删除、点击或发送图标插入 composer 并聚焦（`controller.usePrompt`）。
- **右栏（`RightPanel.tsx` / `collapse.js`）**：`rightOpen` 默认 false（`initialChromeState` 改动 + `tests/collapse.test.mjs` 更新；持久化偏好仍优先，`openTask`/`terminalOpen`/`setRightTab` 会展开）；移除 Terminal 第三标签（仅 Items / Activity）；Items 紧凑化（`.rp-main` 覆盖 padding / 空态更小）；`TerminalDock` 渲染在底部。
- **终端双形态（`TerminalPanel.tsx` / `controller.ts` / `App.tsx`）**：`variant='dock'|'editor'`；`TerminalDock`（`#terminal-dock`，默认 200px，拖顶边 120–480px，持久化 `tessera.ui.termDockHeight.v1`）；编辑器标签 `kind:'terminal'`（id `terminal`，标题 Terminal，`#view-terminal`）；header 按钮 `terminal-to-editor`（dock → 编辑器）/ `terminal-to-dock`（编辑器 → dock）；`terminalOpenInEditor` / `terminalDockToSidebar` / `terminalToggle`（dock 开关；有编辑器 tab 时切换 Chat↔Terminal 焦点）/ `terminalClose`；`closeTab` / `setActiveTab` 支持 terminal tab；同一 host shell 在两种形态间保持（输出保留、不重启）；`ui.terminal.open` 表示终端在任一形态可见；dock 仅在没有编辑器终端 tab 时渲染（避免双 `#terminal-panel` 重复 id）。
- **composer 工具栏（`Composer.tsx`）**：`.composer-toolbar` 一行：`WorkspaceChip`（basename；弹层：当前路径、路径输入 + Open、最近工作区 `tessera.ui.recentWorkspaces.v1` 最多 6 个，`openWorkspace`/`init` 维护）、`TaskBar`（迁入并压扁为 chips）、`SubagentsChip`、`ContextChip`、模型 chip（未连接时可点开 Session settings；连接后静态）。footer 保留 Chat|Task、ItemSelector、Session settings / 策略 pill、发送/停止；移除 footer 的 model-pill。
- **子代理观察（`Subagents.tsx`）**：`app.subagents` 非空时显示 chip（运行中转圈 + `{n} subagents`）；弹层 `#subagents-pop` 列表（状态图标、任务摘要、状态、步数、耗时、in/out tokens）；点击进详情（任务、模型、步数、耗时、只读、tokens、事件文件路径）；详情在运行中每 1s 通过 `controller.readSubagentLog(events_file)` 轮询子事件 JSONL（绝对路径映射到工作区相对路径后 `host.read`），结束时读一次；mock 下 `events_file` 为空 → 显示「没有记录到事件。」。
- **上下文用量（`Usage.tsx`）**：`ContextChip`（SVG 环 + `{pct}%` 或 `Context`）；`ContextPopover`：模型、`{total} / {window} tokens ({pct}%)`（未设窗口时 `{total} tokens · context window not set`）、进度条（used + buffer）、分类表 System prompt / Project rules / Memory files / Skills index / Built-in tools / MCP tools / Messages + Free space + Autocompact buffer、脚注「总 prompt tokens 来自服务商返回的 usage（精确）；分类占比为估算。」；分类按 `estimated` 原始值等比缩放到 `reported_input_tokens` 使合计精确。
- **每条回答统计（`Chat.tsx` / `pricing.ts`）**：assistant 气泡底部 `.msg-stats`（`data-answer-stats`）：`输入/输出/缓存命中%/tok/s/耗时/≈¥`；耗时 = 上一时间线项 ts → 本 assistant ts（`Date.parse`）；`pricing.ts`：`PRICING`（deepseek-flash 2/0.5/2/8、deepseek-v4-pro 4/1/4/16、mock-agent 1/0.25/1/4 CNY/1M tokens 参考价）、`estimateCostCny`、`fmtCny`、`tokensPerSecond`；未知模型不显示费用。
- **欢迎页 / 状态栏**：welcome CSS 紧凑化（44px 标、22px 标题、12.5px 说明、小建议 chips）；`StatusBar.tsx` 精简为连接/会话 id/工作区 + busy、会话累计 usage chip、余额 chip（`data-balance`，`provider_balance` supported 时 `¥total`，点击 `refreshBalance`，`init` 时 best-effort 拉一次）、语言、terminal、panel。
- **后端**：`crates/tessera-core/src/kernel.rs` 每次有 usage 的模型调用后发 `context/usage`（`context_window`、`reported_input_tokens` = `Usage::total_input()` 精确、`reported_output_tokens`、`cache_read_tokens`、`cache_creation_tokens`、`estimated{system, rules, memory, skills, volatile, tools_builtin, tools_mcp, messages, total}`、`reserve_tokens`、`safety_tokens`；`system_prompt_breakdown()` 每个 `run_loop` 计算一次）；`subagent.rs`：`subagent/started` 增加 `model`、`depth`；`subagent/ended` 增加 `input_tokens`、`output_tokens`、`cache_read_tokens`、`cache_creation_tokens`、`requests`（子日志 `usage/reported` 求和）；`tessera-core` 85 tests（+2）。
- **前端 reducer / mock**：`dist/js/store.js` initialState 增加 `context: null`、`subagents: []`，`applyEvent` 增加 `context/usage`、`subagent/started`、`subagent/ended`；`tests/redesign.test.mjs` +4；`mock-transport.js` `_usage()` 同时发 `context/usage`（窗口 32000，估计分类按固定值 + 余量算 messages），提示词含 `subagent`/`子代理` 时发 started + 延迟 `max(800, delayMs*30)`ms 发 ended（无 events_file）。
- **i18n**：+53 键 × 6 语言（每份词典 731 键；用到键 0 缺失、placeholder 一致）。
- **验证**：typecheck 0 error；`app-bundle.js` 883,817 B（863.1 KiB）/ gzip 238,973 B；`node --test` **59/59**；`cargo test --offline --workspace` **372**；host 16/16；eval 21/21；`release-check.sh` PASSED。Playwright mock 实测：默认右栏收起 & 紧凑会话 & 工作区折叠；右键菜单（恢复 / Fork… / Rewind… / 复制 session id）与 Fork 弹层（seq=24）、`⋯` 触发、点击外部关闭；Prompts 3 条→插入填充 composer→新增（4 条并持久化）→删除（3）；工作区 chip 切到 `/tmp/other-ws` 再回切，最近列表顺序更新；终端 dock（右栏 280、dock 200、单个 `#terminal-panel`、`echo dock-ok` → `dock-ok`）→ 编辑器标签（`TERM Terminal`、`#view-terminal`、输出保留、dock 消失）→ Ctrl+` 回 Chat tab → 再聚焦终端 tab → `terminal-to-dock`（dock 200、running、输出保留）→ 关闭 dock；对话（审批 allow_session 后 4 条回答，统计 `输入 2.1k 输出 64 缓存 42% 169 tok/s 378 ms ≈¥0.0017` 等 4 条，Context 环 14%，弹层 `4.4k / 32.0k tokens（14%）` + 分类行 + 脚注）；子代理 chip 运行中(1)→完成(0)、列表/详情/返回/关闭；dock 拖拽 200→284 并持久化；7 语言 × 1440 + 1280/1024/900（中/德）0 溢出、0 横向滚动、0 残留占位符、0 console error；截图 `d:\My agent\.playwright-mcp\round12\`（home-default、session-menu、fork-dialog、prompts、ws-pop、terminal-dock、terminal-editor、chat-running、chat-stats、context-pop、chat-subagent-chip、subagents-pop、subagent-detail、installed-r12*.png）。
- **安装版冒烟（重建安装包 12,259,676 B / 11.69 MiB，SHA256 `4985cf4741d959f5a67d3c5d509fa1a148bc7ec20661c208f60d9d684ed4cb56`，2026-12-26 15:15）**：安装后 `tessera-desktop.exe` 37,885,083 B、`tessera.exe` 34,537,993 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B；CDP：默认中文；此机沿用上次 WebView 数据故右栏保持展开（全新 profile 默认收起）；dock 200px 位于右栏（280px）底部、真实 PowerShell running（`echo r12-dock-$((2+3))` → `r12-dock-5`）；切编辑器标签（tab `TERM Terminal`、`.top-title` = `Terminal`、输出保留、dock 消失）；Ctrl+` 回 Chat；再聚焦终端 tab 后 `terminal-to-dock` 回 dock（200px、running、输出保留）；关闭 dock；`toggle-bottom` 收起右栏；Prompts 3 条点击插入填充 composer；截图 `d:\My agent\.playwright-mcp\round12\installed-r12.png`、`installed-r12-dock.png`、`installed-r12-editor.png`；卸载 exit 0，目录清除（残留 uninstall.exe 手动删）。
- **局限**：费用为参考价估算（未知模型不显示）；Context 分类占比为估算（总量精确）；子代理实时事件 1s 轮询（mock 无 events_file）；Compact 按钮未做；Prompts/最近工作区仅本地 localStorage。

## 第十三轮（2026-12-26 15:32）：立即压缩 / 面板拖拽调宽 / 子代理事件推送

- **Compact now（RPC `compact`）**：`tessera-core` `Runner::compact_messages`（包装 `compact_with_optional_llm`，`compaction_llm=true` 时走 summarizer 并 emit `context/llm_summary`）；`tessera-rpc` `RpcCommand::Compact`（`{"type":"compact"}`）：运行中 → 错误 `turn already running`；否则 `resume_state(log.events()).messages` 投影历史、前置 `build_system_prompt()` 后压缩，向父日志依次 emit `context/compacted{manual:true,before_messages,after_messages,dropped_messages,evidence_records,summary_chars,llm_summary}`、`context/checkpoint`、`context/snapshot{messages(剔除 system),reason:"manual"}`，响应 `{compacted:true,before_messages,after_messages,dropped_messages,evidence_records,summary_chars,llm_summary}`；无压缩时 `{compacted:false,reason:"nothing to compact",before_messages}`。`tessera-session::derive_messages` 新增 `context/snapshot` 分支（替换历史、剔除 system、清空 call_names），压缩跨轮持久生效；kernel 两处自动压缩（`auto` / `overflow`）同时 emit `context/snapshot`。测试：core 85（既有压缩测试追加 snapshot 断言）、session 3（+`derive_messages_honours_context_snapshot_and_folds_later_events`）、rpc 19（+`rpc_compact_folds_history_emits_snapshot_and_persists`，含二次 compact 返回 `compacted:false`）。前端：`Usage.tsx` Context 弹层头部 `Compact now` 按钮（`data-action="context-compact"`，压缩中 `Compacting…`）→ `controller.compactContext()`；toast `上下文已压缩 — 折叠了 {dropped} 条消息；用量将在下次模型调用后刷新。` / `暂无可压缩的内容。` / `压缩失败：{error}`；reducer `context/compacted` 通知改为 `{before} → {after} messages · {dropped} folded · manual`；mock `compact`：运行中报错、有效消息数 ≤3 → `compacted:false`、否则 emit `context/compacted`+`context/checkpoint` 并返回 `compacted:true`（演示，不改写 mock 历史）。
- **左右栏拖拽调宽并记忆**：`frontend-src/src/layout.ts`（`clampPanelWidth(which, want, viewportW, otherOpenWidth)`：左 168–340、右 220–420、中心列 ≥360px；`loadPanelWidths/savePanelWidths` 读写 `tessera.ui.panelWidths.v1`；`applyPanelWidths` 设置 `--side-w-user` / `--right-w-user` 与 `has-side-w` / `has-right-w` 类）；`components/Resizer.tsx` `PanelResizers` 挂在 `.shell` 内：`#resizer-side`（侧栏右缘）与 `#resizer-right`（右栏左缘）仅在面板展开时渲染，`mousedown` 后监听 window `mousemove` 实时夹取并更新 CSS 变量、`mouseup` 持久化，双击复位并清存储；拖动期间 `body.panel-resizing` 禁选中，`role="separator"` + `aria-label`（`Resize sidebar` / `Resize right panel`）；`App.tsx` 渲染 `<PanelResizers />`；CSS：`.shell.has-side-w{--side-w:var(--side-w-user)}`、`.shell.has-right-w{--right-w:var(--right-w-user)}` 追加在文件末尾（高于响应式默认与 panel-debug/panel-changes 宽度），其后重申 `.shell.sidebar-closed{--side-w:0px}` / `.shell.right-closed{--right-w:0px}`；手柄 `left: calc(52px + var(--side-w) - 4px)` / `right: calc(var(--right-w) - 4px)`，z-index 44，hover/drag 显示蓝线。
- **子代理事件改为推送（去掉轮询）**：kernel 新增 `pub type EventHook = Arc<dyn Fn(u64, &str, &serde_json::Value) + Send + Sync>`、`Runner.event_hook` + `with_event_hook`，`Runner::emit` 在日志锁释放后调用 hook `(seq, kind, &原始 data)`（父日志写入时再次脱敏）；`subagent.rs` 给子 Runner 挂 hook，把每个子事件转发到父日志 `subagent/event{call_id,seq,kind,summary}`（`summarize_child_event`：message/assistant→text/reasoning/tool_call 名，message/user→content，step/started→`step N`，tool/call→`name {args}`，tool/result→`status preview`，turn/ended→outcome，error→message，usage/reported→`in X · out Y · cache Z`，其余紧凑 JSON；单行 ≤~220 字符）；RPC tick 排水父日志 → 前端按普通事件收到推送。前端：reducer `subagent/event` 把 `{seq,kind,summary}` 追加到 `subagents[].events`（每条上限 200，`subagent/ended` 保留）；`SubagentInfo.events` 类型；`Subagents.tsx` 详情直接渲染 `sub.events`（移除本地轮询、`controller.readSubagentLog`、刷新按钮；运行中尚无事件显示 `等待事件…`）；mock 在子代理演示中按 100ms 推送 6 条 `subagent/event`（step/started、tool/call、tool/result、message/assistant、step/started、turn/ended）。
- **i18n**：+9 键 × 6 语言（每份词典 740 键；用到键 0 缺失、占位符一致）。
- **验证**：typecheck 0 error；`app-bundle.js` 894,889 B（873.9 KiB）/ gzip 241,451 B；`node --test` **61/61**；`cargo test --offline --workspace` **374**；host 16/16；eval 21/21；`release-check.sh` PASSED。Playwright mock：侧栏拖拽 212→256、夹取上限 340、刷新保持、双击复位 212（存储 `{}`）；右栏 280→324、刷新保持、复位 280；`立即压缩` toast `上下文已压缩 — 折叠了 2 条消息；用量将在下次模型调用后刷新。`，再点 `暂无可压缩的内容。`；子代理详情运行中推送 4 条（step/started、tool/call `read {"path":"README.md"}`、tool/result、message/assistant），结束后 6 条（+ step/started step 2、turn/ended finished）、状态 已完成、chip running 1→0；0 console error；截图 `.playwright-mcp/round12/r13-resize.png`、`r13-compact.png`、`r13-subagent-push.png`。
- **安装版冒烟（重建安装包 12,263,360 B / 11.70 MiB，SHA256 `ee46abb2f4374e4ac4b64e3f054bef3a43461c995bf0e2c7197e6a74777be2d0`，2026-12-26 15:32）**：安装后 `tessera-desktop.exe` 37,888,334 B、`tessera.exe` 34,664,017 B、`WebView2Loader.dll` 160,880 B、`uninstall.exe` 94,310 B；CDP：清空宽度/折叠存储后 reload → 侧栏 212、右栏收起、中心 1058；拖侧栏手柄 +36 → 248 且 `{"side":248}`、reload 保持 248、双击复位 212 且 `{}`；打开右栏 280 → 拖 -34 → 314 且 `{"right":314}`、双击复位 280；Context 弹层打开含 `立即压缩` 按钮；dock 200px 位于右栏底部（回归）；`ws_set_root` + ▶ 后真实 PowerShell `echo r13-dock-ok` → `r13-dock-ok`；截图 `.playwright-mcp/round12/installed-r13.png`、`installed-r13-compact.png`；卸载 exit 0，目录清除（残留 uninstall.exe 手动删）。
- **局限**：压缩后 `context/usage` 仅在下一次模型调用后刷新（弹层暂时显示旧用量）；mock 的 `compact` 不真正改写 mock 历史；宽度夹取规则见上；`subagent/event` 摘要截断。

## 第十四轮（2026-12-26）：UI 精简（Goose 式堆叠侧栏 / 一行底栏 / 模型按钮 / 无状态栏 / 窄屏浮层）

- **左侧栏改为上下堆叠**（`Sidebar.tsx`）：`panel === 'chats'` 时整栏只显示会话列表；点击活动栏功能图标（Search / Changes / Files / Debug / Skills / Prompts / Plugins）后，功能视图展开在**上方**（`#side-tool`），会话列表常驻**下方**（`#side-sessions`，约 38% 高、最小 112px）；再次点击当前功能图标（`controller.setPanel`）关闭功能视图回到纯会话列表；活动栏移除 Chat 图标（保留 8 项）；侧栏顶部「TESSERA」品牌字样与折叠的 Workspace 输入区删除（工作区切换只在输入框底栏的工作区 chip）；会话头部新增 `+` 新建对话（`controller.newChat`）与刷新；会话行改为单行（状态点 + 标题 + 时间 `HH:MM`，完整 meta 在 tooltip）。
- **统一面板宽度**：删除 CSS 中 `.shell.panel-changes`（400 / 348 / 312px）、`.shell.panel-debug`（312 / 288 / 268px）、`.shell.right-terminal`（380 / 316 / 280px）全部按视图加宽规则（含响应式）。左栏所有视图同一宽度（默认 212，拖拽 168–340），右栏 Items / Activity / 终端 dock 同一宽度（默认 280，拖拽 220–420）。为了在 212px 可用：Debug Launch 表单在侧栏内单列堆叠（`.side-tool .dbg-inline-row`）；Changes diff 行 `white-space: pre` 并在 `.diff-file-body` 内横向滚动；`.panel-resizer` 延伸到底部（状态栏已删除）。
- **输入框一行底栏（`Composer.tsx`）**：删除 `StartOptionsPopover`（大号「会话设置」表单）、开始按钮、policy pill、输入框上方 toolbar 行、下方 `#composer-hint` 提示。`.composer-bottom`（保留 `composer-toolbar` 类与 `#composer-toolbar` id 以复用 chip 样式）左侧：`Chat|Task` 分段、Item 选择器（Task 模式）、工作区 chip、上下文环 `ContextChip`、子代理 chip、`TaskBar`（仅活动任务时出现）、待恢复会话 chip（`!connected && options.resume` 时显示，可 × 清除）；右侧：`ModelPicker` 模型按钮 + 发送/停止。所有弹层向上展开（`.ws-pop` 改为 `bottom: calc(100% + 10px)`）。
- **模型按钮（`ModelPicker`）**：按钮 `[data-action="model-picker"]` 显示 `厂商 · 模型`（连接中显示 `Starting…`）；弹层 `#model-pop` 一行 `#opt-provider`（Mock / DeepSeek / OpenAI-compatible / Anthropic）+ `#opt-model`（placeholder 为新厂商默认模型）；仅 OpenAI-compatible / Anthropic 多一行 `#opt-base-url`；切换服务商调用 `controller.setProvider`（清空 model 以应用新默认）；会话进行中且所选与当前会话不同时显示 `[data-model-pending]` 提示 + 「新建对话」（`[data-action="model-new-chat"]`）；底部显示当前策略 `policyLabel` 与「全部设置…」（打开 Settings）。`util.ts` `defaultModelForProvider('anthropic')` 改为 `claude-sonnet-4-5`（与后端默认一致）。
- **Settings「新会话设置」**：`Settings.tsx` 新增 `#settings:session-defaults` 卡：`#opt-policy`、`#opt-context`、`#opt-plan`、`#opt-verify`（绑定 `ui.options`，对新会话生效），说明服务商/模型/Base URL 在输入框右下角模型按钮中设置。
- **自动启动**：未连接时在输入框发送消息由 `controller.sendPrompt` 自动 `startSession`（使用当前 options）；`startSession` 成功后以及每次 `turn/ended` 事件（`controller` `onRecord`）都调用 `refreshSessions()`，使新会话的标题 / 事件数立即出现在下方会话列表（无需手动刷新）；因无工作区无法启动时 toast 提示，草稿保留；`controller.ts` 删除 `toggleSessionSettings` 与 `ui.sessionSettingsOpen`（types/store 同步删除）。
- **移除窗口底部状态栏（删 `StatusBar.tsx`）与顶栏重复 chip**：`App.tsx` 不再渲染 `<footer id="statusbar">`；`TopBar` 删除 policy / model chip，新增终端开关图标（`[data-action="toggle-terminal"]`，继承原状态栏的 active/running 逻辑）与左侧栏开关（`[data-action="toggle-sidebar"]`，新 `PanelLeftIcon`）；语言切换在 Settings（7 语言按钮），余额在 Settings。活动栏 tooltip：已激活功能图标显示 `{title} — click again to close`。
- **响应式 / 窄屏（< 860px）**：`dist/js/collapse.js` `initialChromeState` 在 `width < 860` 时强制返回两抽屉关闭（覆盖持久化偏好；≥860 行为不变）；`App.tsx` resize 监听：窗口缩到 <860 时关闭已打开的两抽屉（直接 `patchUi`，不改写持久化）。CSS `@media (max-width: 860px)`：`.shell` 网格改为 `52px 0 minmax(0,1fr) 0`，`.sidebar` / `.rightpanel` 改为固定浮层抽屉（`width: min(320px, calc(100vw - 52px))`，左侧 `left:52px`、右侧 `right:0`，带阴影），隐藏 resizer，顶栏/输入框/欢迎页紧凑化，Settings 单列；聊天与输入框始终占满宽度（修复之前窄窗口下右侧面板/侧栏挤占列导致主区 0 宽、右侧大片空白、输入框消失的问题）。
- **i18n**：+8 键 ×6 词典（`New session settings`、`Provider, model and Base URL are set from the model button at the bottom-right of the composer.`、`Switch provider & model`、`Current session uses {active}. Changes apply to a new session.`、`All settings…`、`{title} — click again to close`、`Expand sidebar`、欢迎页无工作区提示改写）；用到键 0 缺失、占位符一致。
- **验证**：typecheck 0 error；`app-bundle.js` 879.3 KiB；`node --test` **61/61**（collapse 测试新增窄屏断言）；host 16/16；workspace 374；eval 21/21；`release-check.sh` PASSED。Playwright mock（1440×900 / 1024×768 / 800×700 / 435×900，0 console error、0 warning、0 横向溢出）：旧状态栏 / 开始表单 / 会话设置 pill / 顶栏 chip / 侧栏 Workspace 全部不存在；左栏 8 个视图宽度均 212（1024 下 200）、右栏 Items/Activity 均 280（1024 下 250）；模型按钮 `Mock·mock-agent` → DeepSeek `DeepSeek·deepseek-flash`（无 Base URL）→ Anthropic `Anthropic·claude-sonnet-4-5`（显示 Base URL，可填自定义模型）→ Mock；Settings 新会话设置可改并同步到模型弹层 footer；Mock 发送 `hello round14` 自动启动（无需开始按钮）→ 审批（本会话允许）→ 4 条回答统计脚注、Context 弹层 `4.4k / 32.0k tokens（14%）`、`立即压缩` toast `上下文已压缩 — 折叠了 2 条消息…` 与时间线通知 `Context compacted 5 → 3 messages · 2 folded · manual`；会话中切 DeepSeek 显示提示 + 新建对话 → 按钮变 `DeepSeek·deepseek-flash`；顶栏终端开关打开右栏终端 dock（右栏仍 280）、语言 EN↔中文往返；435px：默认两抽屉关闭、主区 383 全宽、输入框 363 宽且分两行右对齐、右抽屉浮层 320 覆盖（主区仍 383）无空白、侧栏浮层 320 显示 Files 功能（顶部）+ 对话会话（底部）、点击 Files 再次关闭功能视图、800px 缩窗自动关抽屉；截图 `.playwright-mcp/round14/*.png`。
- **安装版 CDP 冒烟**（`D:\Applications\Tessera`，1322×744，Windows GNU）：新版 UI 就位（无状态栏 / 无开始表单 / 无 Chat 图标 / 模型按钮 `Mock·mock-agent`、`打开工作区…` chip、顶栏终端与侧栏开关）；通过工作区 chip 打开 `C:\Users\九卿\AppData\Local\Temp\tessera-r14-ws` → 输入框回车自动启动真实 sidecar（mock provider）→ 回复 `mock done`、`Plan skipped`、`回合完成 · 无需验证`、topbar 会话 id；Files 功能 + 对话会话堆叠、侧栏 212 / 右栏 280、Files 顶部视图 212、模型按钮切换 DeepSeek 显示当前会话提示 + 新建对话 → 按钮 `DeepSeek·deepseek-flash`、新建对话后回到欢迎页、切回 Mock、侧栏开关正常；截图 `round14/installed-r14-picker.png`。
- **安装包**：重建安装包 `Tessera_0.1.0_x64-setup.exe` **12,264,902 B / 11.70 MiB**，SHA256 `efecddbe3ec6907db3252127ee10b7636e9eb46816ab59141689af20d77c209b`；安装到 `D:\Applications\Tessera`：`tessera-desktop.exe` 37,950,797 B、`tessera.exe` 34,664,261 B（SHA256 `a989f79ca76efc8252e3580e20f2a088b35bdc868c40150a8f25890e1cbd3dbd`，独立 CLI 同步更新）、`uninstall.exe` 94,310 B、`WebView2Loader.dll` 160,880 B；静默安装覆盖升级后 CDP 复测通过（保留用户 WebView2 本地数据，未卸载）。
- **局限**：窄屏浮层抽屉无遮罩/手势，仅浏览器 mock 435×900 实测（未在真实手机/触摸设备验证）；桌面窗口最小 1000×640 不触发窄屏模式；默认 212px 侧栏内 Changes diff 横向滚动、Debug 表单堆叠（可拖宽至 340）；窗口底部状态栏已移除（余额/语言在 Settings、终端在顶栏图标）；旧 i18n 键（Start session/Session settings 等）保留在词典中但不再使用。

## 启动黑框修复（2026-12-26）：窗口等首帧渲染后再显示

- **现象 / 根因**：打开软件先出现一个黑色的框，过一会儿才显示主界面。`tauri.conf.json` 的窗口默认 `visible: true`，所以原生窗口在 WebView2 初始化 + 加载 `editor-bundle.js`（约 822 KB）+ `app-bundle.js`（约 880 KB）+ React 挂载之前就显示出来了；Windows 上 WebView2 尚未绘制第一帧时表面为黑色（且 `setup()` 还要把窗口从配置的 1280×800 调成 86% 屏幕并居中，进一步暴露空窗）。
- **修复**：
  - `src-tauri/tauri.conf.json`：主窗口增加 `"visible": false`、`"backgroundColor": "#F7F9FC"`（原生窗口层浅色兜底；Tauri 2.13 `WindowConfig.background_color` 接受十六进制字符串）。
  - `src-tauri/src/main.rs`：新增 `#[tauri::command] fn ui_ready(app: tauri::AppHandle)`（`get_webview_window("main")` → `show()` + `set_focus()`）并注册进 `generate_handler!`；`setup()` 里显示器选择改为 `current_monitor().ok().flatten().or_else(|| primary_monitor().ok().flatten())`（隐藏窗口时 `current_monitor` 可能为 None），并启动 2.5s 兜底线程：若前端因异常未调用 `ui_ready` 且窗口仍不可见则 `show()` + `set_focus()`。
  - `frontend-src/src/main.tsx`：`flushSync(() => createRoot(rootEl).render(<Root />))` 同步提交首帧，再 `controller.init()`，随后立即 `window.__TAURI__.core.invoke('ui_ready')`（不用 `requestAnimationFrame`/定时器，避免隐藏窗口的 WebView2 节流；浏览器 mock 模式无 `__TAURI__` 时跳过）。
  - `dist/index.html`：`<head>` 内联 `<style>html, body { margin: 0; background: #f7f9fc; }</style>`，styles.css 解析前就是浅色底。
- **验证**：`build-host.sh`（debug）与 `package-installer.sh`（release + NSIS）均编译通过；调试宿主进程启动后约 **1.33s**、安装版约 **1.06s** 主窗口句柄出现（标题 `Tessera`），CDP 可见 DOM 已渲染（`#root` 有子节点、模型按钮 `Mock·mock-agent`）、`__TAURI__.core.invoke('ui_ready')` 返回成功、无旧状态栏 / 开始表单；未出现空窗。安装包更新为 `Tessera_0.1.0_x64-setup.exe` **12,264,902 B**，SHA256 `efecddbe3ec6907db3252127ee10b7636e9eb46816ab59141689af20d77c209b`；独立 CLI 不变（34,664,261 B，SHA256 `a989f79c…`）。`node --test` 61/61、host 16/16 复跑通过。

## 第十五轮（2026-12-26）：护眼配色主题（默认 / 米黄 / 护眼绿 / 豆香 / 豆沙）+ 响应式缩放确认

- **主题模型**：`dist/js/theme.js`（纯 ESM，可被 node 直接测试）：`THEME_STORAGE_KEY = 'tessera.ui.theme.v1'`、`DEFAULT_THEME = 'light'`、`THEMES = [{id,label,swatch,accent}]`（light 默认 / cream 米黄 / green 护眼绿 / oat 豆香 / beans 豆沙）、`normalizeTheme`（非法值回退 light）、`loadTheme/saveTheme`（localStorage，坏存储容错）、`applyTheme(el,id)`（非默认主题写 `<html data-theme="<id>">`，默认移除属性）。`frontend-src/src/theme.ts` 提供响应式封装：`initTheme()`（启动读取并应用）、`getTheme()`、`subscribeTheme()`、`setTheme(id)`（立即切 CSS 变量 + 持久化 + 通知订阅者）。
- **Settings →「主题」卡**（`Settings.tsx`，位于 Language 卡旁）：5 个带色点的按钮 `data-action="set-theme-<id>"`、`aria-pressed`，点击即时切换；说明文字「护眼配色主题立即生效，并在本机记住选择。」；`SettingsOverlay` 用 `useSyncExternalStore(subscribeTheme, getTheme)` 同步选中态。
- **首帧前应用**：`dist/index.html` 在 `<link rel="stylesheet">` 前内联脚本读取 `tessera.ui.theme.v1` 并设置 `data-theme`（合法 id 才设置）；`main.tsx` 在 `flushSync` 首帧渲染前调用 `initTheme()`；内联首屏背景 `background: var(--canvas, #f7f9fc)` 随主题。
- **调色板（`dist/styles.css` 末尾 `round 15` 段）**：`:root` 增加 `--primary-ink / --primary-ink-2 / --editor-active / --brand-1 / --brand-2 / --brand-border / --brand-ink`；四套护眼主题以 `html[data-theme="<id>"]` 覆盖全部变量（canvas / canvas-top / surface / surface-2 / surface-3 / border / border-strong / text / text-2 / muted / placeholder / primary / primary-hover / primary-soft / primary-soft-2 / primary-ink / mint / violet / success / warning / danger 及其 soft 色 / user-bubble / user-bubble-2 / assistant-bubble / editor-active / brand / shadow）：
  - 米黄 cream：纸感米黄 `#f5eedd` / 表面 `#fdf9ef` / 主色焦糖棕 `#8a5a1e`；护眼绿 green：豆沙绿纸 `#e6f0e4` / 表面 `#f5f9f3` / 主色深绿 `#2f7d4f`；豆香 oat：燕麦米灰 `#f2efe3` / 表面 `#fbfaf3` / 主色橄榄 `#5f6f32`；豆沙 beans：暖豆沙 `#f4e9e3` / 表面 `#fcf6f2` / 主色豆沙红 `#9c5b52`。用户气泡渐变起点/终点均选深色以保证白字对比度（约 ≥4.5:1）。
  - 原先硬编码的蓝色/白色中性色改为变量：`.chip-soft/.pill-btn.active/.pill-btn.static/.btn.soft-blue/.opt-toggle.on/.dbg-pill.running/.dbg-frame.active/.resume-pill/.resume-chip/.apr-context/.td-live` 用 `--primary-ink`/`--primary-soft-2`；任务/事件/材料/QuickOpen/Debug watch 等蓝色文字改 `--primary-ink`；`diff-note/review-note/mention-row/td-live-head` 改 `--primary-ink-2`；`.term-prompt/.dbg-session-dot.stopped` 改 `--primary`；`.diff-hunk-head/.diff-line:hover/.review-notes-panel/.td-live/.plan-card/.term-output/.terminal-panel/.term-dock/.term-head/.composer-card/.item-card/.catalog-card` 背景/边框改变量；滚动条 thumb 用 `--border-strong/--muted`；`.send-btn:disabled { background: var(--primary-soft-2) }`。
  - `icons.tsx` `BrandMark` 的渐变 stop / 描边 / "Tea" 文字改 `var(--brand-*)`，四套主题有各自 tinted 品牌瓦片；`frontend-src/editor.js` CodeMirror 主题的编辑器背景、文字、光标、gutter、断点 gutter、activeLine、activeLineGutter、选区、匹配括号、面板、搜索框、按钮、折叠占位、tooltip 与补全选中项全部改 CSS 变量（带回退），随主题即时变化；语法高亮（HighlightStyle）保持浅色系固定色。
- **i18n**：+7 键 ×6 词典（Theme/Default/Cream/Eye-care green/Soy milk/Bean paste 及主题说明；各词典 755 条；用到键 0 缺失、占位符一致）。
- **验证**：typecheck 0 error；`node --test` **64/64**（新增 `tests/theme.test.mjs` 3 个测试）；workspace 374、eval 21/21、host 16/16、`release-check.sh` PASSED。Playwright mock（1450 宽）：Settings 列出 `默认/米黄/护眼绿/豆香/豆沙`，逐一切换后 `data-theme` / `localStorage` / `aria-pressed` / `body` 背景 / `--primary` 全部正确（米黄 `rgb(245,238,221)`、护眼绿 `rgb(230,240,228)`、豆香 `rgb(242,239,227)`、豆沙 `rgb(244,233,227)`），刷新后保持；豆香主题打开 README.md，`.cm-editor` 背景 `rgb(251,250,243)`、gutter `rgb(242,239,226)`、activeLine `rgb(235,232,213)` 跟随；0 console error / 0 warning / 0 横向溢出；502px 窗口下 Settings 单列（sheet 426 宽）且 5 个主题按钮可用；截图 `.playwright-mcp/round15/theme-*.png`、`settings-theme-*.png`、`theme-oat-editor.png`、`narrow-settings-themes.png`。
- **响应式缩放排查（用户反馈“浏览器缩小但界面不缩”）**：实测真实浏览器窗口缩放（通过 CDP `Emulation.setDeviceMetricsOverride({width:0,height:0,deviceScaleFactor:0,mobile:false})` 解除 Playwright 的固定视口覆盖，再用 `Browser.setWindowBounds` 依次设窗口 1280/1000/820/640/460）：页面 `innerWidth` 随窗口变化（1267/987/807/627/502），左栏 212→200→(自动收起)0、右栏 280→250→(自动收起)0、主区宽度 723→485→755→575→450、输入框 675→437→735→555→430，全部 0 横向溢出；<860px 时两抽屉自动关闭并以浮层打开，Settings 单列。根因是测试所用 Playwright Chrome 窗口之前被 `browser_resize` 固定了页面视口（`innerWidth` 恒为 900/1440 而真实窗口 `outerWidth` 已变），并非应用本身不响应式；已在测试浏览器解除视口固定（`innerWidth` 跟随 `outerWidth`）。桌面安装版窗口仍按 `tauri.conf.json` 最小 1000×640。
- **安装版 CDP 冒烟**：静默覆盖安装到 `D:\Applications\Tessera`（`tessera-desktop.exe` 37,954,018 B、`tessera.exe` 34,664,261 B）；启动窗口约 1.09s 出现（黑框修复仍生效）；打开 Settings 显示 5 个主题按钮 → 切「护眼绿」后 `data-theme=green`、`localStorage=green`、`body` 背景 `rgb(230,240,228)`、`--canvas=#e6f0e4`、`--primary=#2f7d4f`、`aria-pressed=护眼绿`、0 溢出 → 切回「默认」恢复 `#f7f9fc`；截图 `round15/installed-r15-green.png`、`installed-r15.png`。
- **安装包**：重建 `Tessera_0.1.0_x64-setup.exe` **12,270,438 B / 11.70 MiB**，SHA256 `3a2b24e6933474486e09bb47a75c3df5755e5db81cb659129b8f2013e298d186`；独立 CLI 不变（34,664,261 B，SHA256 `a989f79c…`）。

## 第十六轮（2026-12-26）：借鉴 microsoft/FreeHand（模型选择器价格与上下文窗口 / 会话内切换模型 / 上下文编辑通知 / 会话导出）

来源：`microsoft/FreeHand`（MIT，`51617ce`，v0.2.0 Preview）审计见 `HARNESS-ANALYSIS.md` §26；本轮桌面端改动：

- **模型选择器（`frontend-src/src/components/Composer.tsx` `ModelPicker`、`pricing.ts`、`controller.ts`）**
  - `pricing.ts`：`ModelPricing.contextWindow?`（deepseek-flash / deepseek-v4-pro `128000`、mock-agent `32000`）、`contextWindowFor(model)`、`fmtTokensShort(n)`（32000 → `32k`，1000000 → `1M`）。
  - 弹层新增 `.mp-price`（`data-model-price`）：`价格行`（`Price / 1M tokens (CNY): in ¥… · cache read ¥… · cache write ¥… · out ¥…`；中文界面显示「参考价（元 / 百万 tokens）：输入 ¥… · 缓存读 ¥… · 缓存写 ¥… · 输出 ¥…」；未知模型如 Anthropic 默认模型不显示）+ `data-model-context`（`上下文窗口: 128k`）；切换服务商 / 模型即更新。
  - 所选与当前会话不同（`differs`）时：提示改为 `当前会话使用 {active}。`（`data-model-pending`），按钮两枚：**应用到此会话**（`data-action="model-apply-session"`，`data-apply-target` 为当前模型）与 **新建对话**（`data-action="model-new-chat"`）。
  - `controller.applyModelToSession()`（导出到 `controller`）：未连接 / 无会话 → toast 警告；`app.busy` → toast「请等当前回合结束后再切换模型。」并返回；否则 `await startSession({ resume: sid })`——以**同一 session id** 重启 sidecar，`get_state` 返回新 `provider` / `model`，`events/hydrate` 恢复完整历史；成功后 toast「已在本会话切换到 {model}」。失败路径由 `startSession` 负责 toast 与错误状态。
- **上下文编辑通知（`dist/js/store.js`）**：`case 'context/edit'` → info 通知 `Context edited by model`，detail：drop 为 `#a–#b (n message(s)) dropped · ~X tokens saved`，replace 为 `#a–#b (n message(s)) replaced by a k-char summary · ~X tokens saved`（`tests/store.test.mjs` 新增断言）。
- **样式（`dist/styles.css` 末尾 `round 16` 段）**：`.mp-price` / `.mp-price-line` / `.mp-ctx` / `.mp-note-actions`；`.mp-note` 改用主题变量 `--warning` / `--warning-soft` / `--border`（五套护眼主题下颜色协调）。
- **i18n**：`Current session uses {active}. Changes apply to a new session.` 替换为 `Current session uses {active}.`；新增 5 键（价格行、`Apply to this session`、`Switched to {model} in this session`、等待回合提示、先开始会话提示）×6 词典（各 760 条；字面 `t()` 键 0 缺失、占位符一致；中文译文：`应用到此会话`、`已在本会话切换到 {model}`、`参考价（元 / 百万 tokens）：输入 ¥{input} · 缓存读 ¥{cacheRead} · 缓存写 ¥{cacheWrite} · 输出 ¥{output}` 等）。
- **验证**：typecheck 0；node **65/65**（`store.test.mjs` +1）；Playwright mock 与安装版 CDP 实测见 `RELEASE.md` 第十六轮行；截图 `.playwright-mcp/round16/`：
  - `r16-01-mock-price.png`（mock-agent：输入 ¥1 / 缓存读 ¥0.25 / 缓存写 ¥1 / 输出 ¥4，上下文窗口 32k）
  - `r16-02-deepseek-price.png`（DeepSeek：2 / 0.5 / 2 / 8，128k；Anthropic 未知模型无价格行）
  - `r16-03-pending-two-actions.png`（改 `mock-2` 后待应用提示 + 「应用到此会话 / 新建对话」）
  - `r16-04-applied-to-session.png`（浏览器 mock：点击应用 → `Mock · mock-2`，toast「已在本会话切换到 mock-2」）
  - `r16-05-session-export.png` + `r16-session-export.html`（CLI `sessions export` 生成的单文件 HTML）
  - `r16-06..08-installed-*.png` + `r16-desktop-session-export.html`（安装版真实 sidecar：同一 session 恢复、历史保留、安装版 CLI 导出真实桌面会话）
- **局限**：`应用到此会话` 依赖 sidecar 重启恢复（旧进程内后台 shell job / 调试会话不保留；运行中回合会拒绝）；浏览器 mock 恢复只显示固定种子历史；参考价为手工维护的 CNY 参考价，未知模型不显示；上下文 chip 在恢复后要等下一次模型调用才刷新（原有行为）。

## 第十七~十九轮（2026-12-26）：豆沙绿 + 纯黑主题 / 设置中心化 + 模型与 API（服务商与 API Key）/ 豆沙绿 v2 分层配色

用户反馈依次为：①「我要的是豆沙绿，不是豆香和豆沙…还应该有一种纯黑的主题」；②「设置里面需要有能够支持输入 openai、anthropic 的接口的地方和输入 apikey 的地方…设置过于臃肿，可以单独有按钮打开对应不同的设置界面」；③「颜色搭配看起来很突兀…标题至少不能是白色吧，左边侧边栏是不是颜色太浅了…参考一下 vscode 里面的主题设计」。

### 主题（第十七轮 + 第十九轮）

- `dist/js/theme.js`：`THEMES` = `light`（Default/默认）、`cream`（Cream/米黄）、`green`（Bean green/豆沙绿，swatch `#c7edcc`）、`black`（Pure black/纯黑，swatch `#000000`）；删除 `oat`（豆香）与 `beans`（豆沙），旧持久化 id 归一化为默认主题。`tests/theme.test.mjs` 更新（含"移除的调色板回退到默认"断言）。
- `dist/index.html` 首帧前内联脚本允许 `cream|green|black`；i18n 主题标签（`Bean green`/`Pure black`）与说明键（`Color themes apply instantly and are remembered on this device.`）×6 词典。
- **豆沙绿 v2（round 19）**：以 `#C7EDCC` 为画布，参考 VS Code 主题的 chrome/editor 分层思路给出同色系深浅阶梯，全部改为变量（不再有近白色面板）：
  - 活动栏 `#a9d7b0` → 侧栏/右栏 `#b6e0bb` → 画布 `#c7edcc`（`--canvas-top #c4ebc9`）→ 卡片/输入框/弹窗/激活标签 `#d6f0d9`（`--surface-2 #c0e8c5`、`--surface-3 #b3dfb9`、`--border #a1cfa7`、`--border-strong #84b78c`、`--text #142e1d`、`--text-2 #2d4c38`、`--muted #4d6d57`、`--primary #256b41`、`--primary-hover #1d5a36`、`--primary-soft #a6d8ae`、`--primary-soft-2 #8cc697`、`--primary-ink #195a34`、`--assistant-bubble #d9f2dc`、`--editor-active #b9e3c0`、mint/violet/success/warning/danger 及其 soft、user-bubble、brand、阴影全部绿色调）。
  - round 19 段 `html[data-theme="green"]` 覆盖：`.rail` / `.sidebar` / `.rightpanel` 背景；`.rail-btn`（muted 色，hover surface-2，active 为 canvas 色 + border 描边 + primary-ink 图标）；`.tab:hover` → surface-2、`.tab.active` → surface（不再是白胶囊）；`.sid-chip` `.chip` `.sb-chip` `.verify-summary` `.office-check code` → surface；`.task-summary` `.session-row:hover` → surface-2；`.session-row.active` → surface。
- **纯黑（round 17）**：`html[data-theme="black"]`（`color-scheme: dark`）：`--canvas #000000`、`--surface #0c0c0c`、`--surface-2 #141414`、`--surface-3 #1d1d1d`、`--border #242424`、`--border-strong #3a3a3a`、`--text #ededed`、`--text-2 #c4c4c4`、`--muted #8f8f8f`、`--primary #3b9bff`、`--primary-soft #0f2238`、`--primary-soft-2 #17365a`、`--primary-ink #6cb0ff`、`--user-bubble #2563eb`、`--assistant-bubble #151515`、`--editor-active #10151c`、mint `#2dd4bf` / violet `#a78bfa` / success `#3ddc97` / warning `#f3b545` / danger `#ff7b72` 及各自 soft（深色底）、黑色阴影；外加约 60 条 `html[data-theme="black"]` 覆盖修正基础 CSS 里剩余的浅色硬编码（assistant 气泡文字、md code、tool-card 边框、tool-preview/stderr、term-pre/error/prompt.off/input::placeholder、term-resize-grip、ctx-bar-buffer、switch-slider、session-dot、rail-btn、sid-chip/tab:hover/chip/sb-chip/verify-summary/task-summary/office-check code 的半透明白、item-body、diff-note-editor/hunk hover、warn/amber 边框与文字、verify/outcome/chip-ok/td-error/error-note/office-check/chip-danger 边框、qo-row.active、tree svg/qo-ico、搜索与命中 mark、diff-line.add/del 文字与 hover、diff-ln.old、diff-banner/review-notes-title/review-note-card、kind-function/struct、wt-chip、dbg-local-name/stop log/cond、sub-ico/status tone、sb-term.active）。
- **CodeMirror 语法高亮跟随主题**：`frontend-src/editor.js` 的 `HighlightStyle` 颜色改为 `var(--syn-*, fallback)`（keyword/string/number/comment/function/def/type/property/operator/meta/heading/link/invalid），`.cm-stopped-line` 改用 `--stopped-line-bg/bar`；`:root` 定义浅色默认值（与原硬编码一致），`html[data-theme="black"]` 覆写为暗色（`#7aa2ff` / `#7ec699` / `#f0a35e` / `#7d7d7d` / `#c3a6ff` / `#e8e8e8` / `#5fd0e6` / `#b3b3b3` / `#9c9c9c` / `#f2f2f2` / `#6cb0ff` / `#ff6b6b`）。

### 设置中心（第十八轮）

- `Settings.tsx` 重写：`SettingsOverlay` 头部在入口页显示盾牌图标 + 「设置 / 选择要配置的分类」，子页显示返回按钮（`data-action="settings-back"`）+ 页标题/副标题；内容区 `data-settings-page` = `home` | `appearance` | `providers` | `session-defaults` | `trust` | `about`。
- 入口页 `settings-hub`：5 个分类按钮 `data-action="settings-open-<page>"`（图标 + 标题 + 当前状态摘要 + 箭头）：
  - `appearance` 外观与语言（摘要：当前主题 · 当前语言）→ 主题卡（`#settings:theme`，4 个 `set-theme-*`）+ 语言卡（`#settings:language`，7 个 `set-lang-*`）
  - `providers` 模型与 API（摘要：已保存 N 个服务商 或 「OpenAI / Anthropic 接口与 API Key」）→ `ProvidersPage`
  - `session-defaults` 新会话设置（摘要：策略 · 上下文窗口）→ `#settings:session-defaults`（策略/上下文窗口/Planner/验证门禁）
  - `trust` 工作区信任与配置（摘要：信任状态 · 根目录）→ `#settings:trust`
  - `about` Host、余额与当前会话（摘要：Tessera 版本 · host）→ `#settings:host` + `#settings:balance` + `#settings:session`
- `controller.openSettings(page = 'home')`、`setSettingsPage(page)`；ui 状态新增 `settingsPage`、`profiles`、`activeProfileId`。i18n 新增 67 键 ×6（词典各 826 条）。

### 模型与 API：服务商档案与 API Key（第十八轮）

- **宿主** `src-tauri/src/providers.rs`：`ProviderProfile { id, name, note, website, kind: anthropic|openai, base_url, api_key, auth: x-api-key|bearer, model }`，保存到 `<tessera_config::default_config_dir()>/providers.json`（`{version:1, profiles:[…]}`；Unix 0600）。校验：名称必填 ≤80 字符；`base_url` 必须 `http://`/`https://` 且不含空白/控制字符；`kind` 归一化（openai/claude 别名）；`auth`：Anthropic → `x-api-key`（默认）或 `bearer`，OpenAI 兼容恒为 `bearer`；官网无 scheme 自动补 `https://`。`public_view()` 不含 `api_key`，只给 `has_key` 与 `key_hint`（前 3 + `…` + 后 4，短 Key 为 `••••`）。`upsert` 编辑时 `api_key` 留空保留原 Key；`delete`；`resolve_start` → `StartProfile { provider: anthropic|openai-compatible, base_url, model, api_key, auth }`。单测 4 个。
- **宿主命令**（`main.rs`）：`providers_list` → `{profiles, path}`；`providers_save(profile)` → `{profiles, saved_id}`；`providers_delete(id)` → `{profiles}`；`providers_fetch_models(args)` → 校验 kind/base_url，取 draft key 或已保存 key，调用 `tessera models --kind … --base-url … [--bearer]`，`TESSERA_API_KEY` 只放在子进程环境变量里；失败把 CLI stderr 作为错误返回。`rpc_start`：`RpcStartOptions.profile_id` → 宿主解析档案，覆盖 provider/base_url/model，`cmd.env("TESSERA_API_KEY", key)`、`cmd.env("TESSERA_ANTHROPIC_AUTH", "bearer"|"x-api-key")`（argv 不含 Key）。
- **sidecar**：`tessera-cli/src/config.rs` Anthropic 分支读取 `TESSERA_ANTHROPIC_AUTH`（`bearer` → `AnthropicProvider::with_bearer(true)`）；`tessera-llm/src/anthropic.rs` 新增 `auth_bearer` 字段 + `with_bearer`（`Authorization: Bearer` 或 `x-api-key`，仍带 `anthropic-version`）+ 本地捕获请求头单测；`tessera-llm/src/models.rs`：`ModelInfo {id, display_name?}`、`models_url(kind, base)`（openai → `{base}/models`；anthropic → `{base}/v1/models` 或 base 以 `/v1` 结尾时 `{base}/models`）、`validate_base_url`、`parse_models`（`data[].id`，去重排序，容错 `name`/裸数组）、`list_models(kind, base, key, bearer)`（20s 超时；非 2xx → `HTTP {status}: {body≤300}`）；单测 6 个（URL、校验、解析、OpenAI bearer 请求头、Anthropic x-api-key/Bearer 请求头、错误/缺 Key）。
- **CLI**：`tessera models --kind openai|anthropic --base-url URL [--bearer] [--json]`（`run::models`：Key 取 `TESSERA_API_KEY`（或 `ANTHROPIC_API_KEY`/`OPENAI_API_KEY`/`DEEPSEEK_API_KEY`），成功打印 `{kind, base_url, models}`，失败 stderr + 退出码 2）。实测 Command Code 中转 `https://api.commandcode.ai/provider` 返回 119 个模型（`--kind anthropic` 带/不带 `--bearer` 与 `--kind openai` 均可）。
- **前端**：
  - `dist/js/host-tauri.js`：`providersList/providersSave(profile)/providersDelete(id)/providersFetchModels(args)`；`dist/js/host-browser.js`：mock 实现（localStorage `tessera.browser.providers.v1`，`providersFetchModels` 返回按 kind 的假模型列表，URL 含 `fail|invalid|offline` 时抛错），同样的公开视图/掩码/校验规则。
  - `controller`：`refreshProfiles()`（`init()` 与 `refreshSettings()` 自动调用）、`saveProvider(draft)`（成功 toast「已添加/已保存服务商」）、`deleteProvider(id)`、`fetchProviderModels(args)`；`startSession`：`options.provider` 为 `profile:<id>` 时 `startOpts.profile_id = id`、`provider = profile.kind`、`model = options.model || profile.model || null`（不发 base_url），成功后 `patchUi({ activeProfileId: id })`；`newChat` 清空 `activeProfileId`。
  - `Composer.tsx` ModelPicker：服务商下拉内置 4 项 + `<optgroup label="已保存的服务商">`（`profile:<id>`，显示档案名）；`kindToProvider()` 把 `openai` 映射为 sidecar 的 `openai-compatible`（`differs`/标签比对用）；选中档案时隐藏 Base URL 输入，显示 `.mp-profile`（请求地址、`API Key 已保存（sk-…cdef）`/`未保存 API Key`、「管理服务商…」`data-action="model-open-providers"` → `openSettings('providers')`）；连接后若 `activeProfileId` 匹配当前 provider kind 则模型按钮显示档案名（`Installed Test · deepseek-flash`）。
  - `Settings.tsx` `ProvidersPage`：列表态（说明、`data-action="prov-new"` 添加服务商、档案卡 `data-provider-id`：名称、`OpenAI-compatible`/`Anthropic Messages` 标签、Bearer 标签、备注、请求地址、默认模型、掩码 Key、`prov-edit` 编辑、`prov-delete` → `prov-delete-confirm`/`prov-delete-cancel` 两步确认、「已在输入框的模型按钮中选中」）与表单态：名称* `#prov-name`、备注 `#prov-note`（占位「例如：公司专用账号」）、官网链接 `#prov-website`、API Key* `#prov-key`（password/text 切换 `prov-toggle-key`，复制已输入内容 `prov-copy-key`，已保存提示 `data-prov-hint`，占位「已保存（sk-…cdef）——留空保持不变」）、请求地址* `#prov-base-url`（下方实时显示 `https://…/chat/completions` 或 `…/v1/messages`）、`<details class="prov-adv">` 高级选项（接口格式 `#prov-kind`、Anthropic 认证方式 `#prov-auth`、默认模型 `#prov-model` + 「获取模型列表」`prov-fetch-models` + 模型 chip `.prov-model-chip`、快速填入 `prov-preset`：Anthropic / OpenAI / DeepSeek）、消息区 `data-prov-msg`、保存 `prov-save` / 取消 `prov-cancel`。
  - CSS：round 17/18/19 段追加（`.settings-hub*`、`.settings-page*`、`.prov-*`、`.mp-profile*` 等）。

### 验证

- typecheck 0；`app-bundle.js` 950.5 KiB；`node --test` 65/65；Rust workspace 395（llm 21 / core 90 / tools 64 / cli 36）；host 20/20；eval 21/21；`release-check.sh` PASSED。
- Playwright mock 截图：`.playwright-mcp/round17/`（豆沙绿/纯黑设置页、纯黑审批/聊天/编辑器）、`round18/`（纯黑 hub、纯黑服务商表单、模型按钮档案、豆沙绿 hub、豆沙绿服务商列表）、`round19/`（豆沙绿 v2 欢迎页/聊天页、安装版 hub、安装版档案会话）。
- 安装版 CDP 实测：见 `RELEASE.md` 第十七~十九轮行（豆沙绿计算色、真实 `tessera.exe models` 401 回显、档案会话 Key 经环境变量送达、删除档案清理 `providers.json`）。
- 安装包 12,369,070 B SHA256 `d53d484a…7f26`；独立 CLI 35,043,188 B SHA256 `3bfddd4d…c8b7`；安装版 `tessera-desktop.exe` 37,983,367 B。
- **局限**：原生窗口标题栏不随主题变暗（第二十轮已修复，见下）；`providers.json` 明文（未用系统凭据加密）；API Key 不回显；「获取模型列表」依赖端点 `/models`；档案只在模型按钮选中后用于新会话；`tessera models` Key 只取环境变量。

## 第二十轮（2026-12-26）：原生窗口标题栏跟随主题（Windows DWM caption 着色）

用户反馈：「已知限制：原生窗口标题栏是系统绘制的…需要你更改，为什么 vscode 可以显示对应颜色？你尝试适应一下」。VS Code 的标题栏颜色来自其窗口框架（Electron 自绘 title bar / 主题 `titleBar.activeBackground`）；Tauri（wry）走系统原生标题栏，但 Windows 11 的 DWM 允许按窗口设置标题栏颜色——本轮用它实现同效果。

- **宿主 `src-tauri/src/window_theme.rs`**（无新增 crate 依赖）：
  - `colorref("#rrggbb") -> Option<u32>`：`COLORREF = 0x00BBGGRR`（R 低字节）。
  - `caption_theme(theme) -> CaptionTheme { caption, text, border, dark }`：light `#eff3f8 / #1f2a37 / #d9e2ec`；cream `#eee3cc / #3b3324 / #d3c3a3`；green（豆沙绿）`#b6e0bb / #142e1d / #a1cfa7`（取侧栏色 `#b6e0bb` 作标题栏，与左右栏同色）；black `#000000 / #ededed / #242424` 且 `dark = true`（沉浸式深色模式 → 白色 min/max/close 按钮与浅色标题文字）；未知/旧（oat/beans 等）id 回退 light；大小写/空白宽容。
  - `apply(hwnd, theme) -> u32`：`#[link(name = "dwmapi", kind = "raw-dylib")]` 直接声明并调用 `DwmSetWindowAttribute`（GNU 工具链 sysroot 无 `libdwmapi.a`，raw-dylib 直接生成导入项即可）：`DWMWA_USE_IMMERSIVE_DARK_MODE`=20（返回非 0 时回退 Windows 10 旧值 19）、`DWMWA_CAPTION_COLOR`=35、`DWMWA_TEXT_COLOR`=36、`DWMWA_BORDER_COLOR`=34；空句柄返回 0，任何失败忽略不 panic；非 Windows 为 no-op。Windows 11 全部属性生效；Windows 10 忽略颜色属性，仅深色模式标志对纯黑生效（浅色标题栏）。
  - 单测 3 个：`colorref_is_bgr_order`、`caption_palettes_per_theme`（四套 + 旧 id 回退 + trim/大小写）、`apply_with_null_handle_is_a_noop`。
- **宿主命令** `set_window_theme(app, theme)`（`main.rs`）：`app.get_webview_window("main")` → `win.hwnd()` → `window_theme::apply(h.0 as isize, &theme)`，总是 `Ok(())`；已加入 `generate_handler!`（在 `ui_ready` 附近注册）。
- **前端**：
  - `main.tsx`：首帧 `flushSync` 渲染后先 `invoke('set_window_theme', { theme: getTheme() })`，成功或失败（旧宿主/浏览器 mock）都接着 `invoke('ui_ready')` 显示窗口——窗口出现时标题栏已是主题色，无闪色。
  - `Settings.tsx`：主题按钮 `onClick` 里 `setTheme(th.id); void controller.setWindowTheme(th.id);`（切换即时重着色）。
  - `controller.ts`：`setWindowTheme(theme)`（`host.setWindowTheme` 的容错封装，已加入 `controller` 对象）；`types.ts` `HostBridge.setWindowTheme`；`host-tauri.js` `setWindowTheme: (theme) => invoke('set_window_theme', { theme })`；`host-browser.js` no-op mock。
- **验证**：host 测试 `bash apps/desktop/scripts/test-host.sh` → **23/23**（+3）；`release-check.sh` PASSED（workspace 395、eval 21/21、node 65/65、CLI 冒烟、host 23）。
  - 调试宿主（CDP + PowerShell `GetWindowRect`/`CopyFromScreen` 屏幕捕获采样标题栏像素）：纯黑 `#000000`（截图中可见白色窗口按钮与浅色 "Tessera" 标题）、豆沙绿 `#B6E0BB`、米黄 `#EEE3CC`、默认 `#EFF3F8`。
  - 安装版（`D:\Applications\Tessera`，1322×744）：启动后标题栏 `#EFF3F8`（已存主题 light）；设置 → 外观与语言 → 豆沙绿 → 标题栏 `#B6E0BB`（整窗呈现与 VS Code 类似的绿色标题栏 + 绿阶内容区）；切纯黑 → `#000000`；最后切回豆沙绿并关闭（持久化 `green`）。截图 `.playwright-mcp/round20/r20-01..05*.png`、`r20-tb-cream.png`、`r20-tb-light.png`。
  - 安装包 **12,377,385 B / 11.80 MiB** SHA256 `240a1dd8ca7e6914922374cdd25e7773995fe1c665a3b3817778ed694886ecf7`；独立 CLI 不变 35,043,188 B `3bfddd4d…`；安装版 `tessera-desktop.exe` 38,093,464 B SHA256 `a7adec1c…`。
- **局限**：Windows 10 无 DWM 标题栏颜色（仅纯黑切换深色标题栏）；colorref 为纯色，不支持渐变/亚克力；Word 式滚动条仍由系统绘制。
