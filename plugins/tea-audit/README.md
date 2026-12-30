# tea-audit — Tea 的安全审计插件（可选，默认不安装，也不编入 Tea）

Tea 的第三方投毒审计门禁（`tea-audit`）作为**可选插件**发布在本仓库的 `plugins/tea-audit/` 目录中：**审计引擎（独立 Rust crate）、提示词、`audit` 技能都在这个目录里，不编入 `te.exe` / `tea-native.exe`，也不随 Tea 默认安装。** 只有你在 **设置 → Plugins → Security audit plugin** 卡片里亲自点击 **Install audit plugin**（下载源码并用本机 `cargo` 编译出 `tea-audit-plugin` 引擎）并 **Enable audit**（或手动 `te plugins install --name tea-audit` → `te plugins enable tea-audit`）后，门禁才会生效。

## 这个插件做什么

- 在第三方 skill / plugin / MCP 定义**安装时**、**首次使用时**（skill 加载、plugin/mcp 启用）以及**内容哈希变化后**自动审计：
  1. 确定性扫描 A–H 规则（指令劫持 / 数据外泄 / 危险执行 / 隐藏内容 / 越权 / 混淆 / 表里不一 / MCP 配置）；
  2. summarizer 角色模型（未配置时用主模型）按版本化审计提示词 `prompts/audit_system.md` 复核；启用后 `skills/audit/SKILL.md` 作为 `audit` 技能进入模型技能索引；
  3. 结果写入台账 `<配置目录>/audit_config.json`；`safe` 或用户 `te audit trust` 后放行；`suspicious` / `malicious` 阻断并给出原因 + 证据与「允许本次 / 信任并记录 / 取消」。
- 启用后，`te skills/plugins install`、`te mcp add`、`plugin_market` 工具的安装/启用、`skill` 工具首次加载以及 `te audit status|list|revoke|trust|rescan|scan` 都经由插件引擎执行；**未安装 / 引擎未编译 / 未启用时这些门禁全部休眠**：安装/启用直接放行，不审计、不写台账，`te audit` 提示去设置安装插件。

## 目录内容

| 文件 | 作用 |
|---|---|
| `plugin.json` | 插件清单（`name: tea-audit`、`version: 1.0.0`、`skills: ["skills/audit"]`） |
| `Cargo.toml` / `Cargo.lock` / `build.rs` | 独立审计引擎 crate（`[workspace]` 脱离 Tea 主 workspace，自带锁文件）；`build.rs` 编译时把提示词与 skill 做 XOR 编码嵌入引擎二进制 |
| `src/lib.rs` 等 | 引擎库：确定性扫描、闸门、台账、runner、提示词拼装 |
| `src/main.rs` / `src/protocol.rs` | `tea-audit-plugin` 二进制：对 Tea 的 JSON-over-stdin/stdout 协议（`gate` / `audit_cli` ops） |
| `tests/` | 引擎自身 65 个集成测试（另 7 个协议单元测试在 `src/protocol.rs`，共 72 个；`cargo test` 在本目录运行；不随 Tea workspace 构建） |
| `skills/audit/SKILL.md` | 审计技能；启用后进入模型技能索引 |
| `prompts/audit_system.md` | 版本化审计系统提示词（由本 crate 的 `build.rs` 编译时读取并 XOR 嵌入） |
| `README.md` | 本文件 |

## 安装 / 启用 / 停用 / 移除

桌面端：**设置 → Plugins → Security audit plugin** 卡片（卡片始终显示启用风险）：

1. **Install audit plugin** —— 从 GitHub 仓库 `JiuQing1134/tea` 的**固定 tag `tea-audit-v1.0.0`**（常量 `AUDIT_PLUGIN_SOURCE_REF`，不再跟随默认分支）按需下载 `plugins/tea-audit/`（不 clone 整个仓库）：下载后先对照 Tea 编译期内嵌的 SHA-256 清单逐个文件校验（文件集合必须完全一致 + 每文件哈希 + 树摘要 `AUDIT_PLUGIN_TREE_SHA256`），校验失败直接中止、不写任何文件；校验通过才复制源码到 `<配置目录>/plugins/tea-audit/` 并用本机 `cargo` 编译引擎 → `bin/tea-audit-plugin[.exe]`（先尝试离线缓存，失败再联网），并在插件目录写入 `INSTALL.json` 记录 `source_ref`、`manifest_sha256`、`file_count`、`verified`、`installed_at_unix`；**需要本机 Rust 工具链（`cargo`）**，首次编译约几十秒；安装后默认**停用**。`plugins/tea-audit/` 有任何改动时必须同步把 `AUDIT_PLUGIN_SOURCE_REF` 指向新 tag 并推送该 tag，否则清单校验会拒绝安装。
2. **Enable audit** —— 显式启用：审计门禁生效，`audit` 技能进入可用技能列表。
3. **Disable audit** / **Remove audit plugin** —— 停用或彻底移除（删除 `<配置目录>/plugins/tea-audit/` 与启用状态）。
4. 若插件源码是通过其它途径（例如通用插件仓库）安装、还没有编译好的引擎，卡片会提供 **Build audit plugin** 按钮补编译；在此之前门禁保持休眠。

命令行等价：`te plugins install --name tea-audit`（下载 + 编译）→ `te plugins enable tea-audit` / `te plugins disable tea-audit` / `te plugins remove tea-audit`。也可以把本仓库作为插件仓库接入：`te sources add JiuQing1134/tea --scope plugins`（注意：从仓库目录安装只复制源码，需要再点卡片上的 **Build audit plugin** 编译引擎）。仓库根目录的 `.claude-plugin/marketplace.json` 声明了指向 `./plugins/tea-audit` 的 `tea-audit` 条目。

## 与 Tea 主程序的边界

- `te.exe` / `tea-native.exe` 不包含任何审计引擎代码、提示词或扫描规则（`crates/tea-audit` 已整体移到本目录；Tea workspace 只保留薄桥接 `tea_workspace::plugins::call_audit_plugin` 与各入口的门禁判断）。
- 每次门禁判定 / `te audit` 命令由 Tea 以「一个 JSON 请求写 stdin → 读 stdout 一个 JSON 回复」的方式调用 `bin/tea-audit-plugin[.exe]`。
- 引擎需要调用审计模型时，会执行 Tea 的隐藏命令 `te __llm_complete`（继承 `TEA_CONFIG_DIR` / provider 环境与 `providers_config.json` / `tea_config.toml`，按 summarizer → 主模型解析目标、30 s 超时），因此插件自身不需要 HTTP 客户端或供应商配置。
- 引擎源码编译依赖来自其 `Cargo.lock`（serde / serde_json / sha2 / time / fs2）；开发或离线环境可设置 `TEA_AUDIT_PLUGIN_PATH`（本地插件目录）与 `TEA_AUDIT_PLUGIN_BIN`（现成引擎二进制路径）绕过下载/编译。

## 启用风险（请先阅读）

1. **杀毒软件误报（真实发生过）**。本插件的 `prompts/audit_system.md` 与 `skills/audit/SKILL.md` 为了让审计模型识别恶意行为，包含大量真实攻击命令样例（例如 `iex (New-Object Net.WebClient).DownloadString(...)`、`powershell -EncodedCommand`、`powershell -ExecutionPolicy Bypass -WindowStyle Hidden`、`certutil -decode`、`base64 -d | sh`、`curl ... | sh`、`rm -rf /`、`id_rsa` 等）。这些是**检测用样本文本**，不是可执行恶意代码；但杀毒软件（如 2026-12-29 本机火绒）的启发式特征可能把它们误判为 `Backdoor/Meterpreter.bd`（病毒 ID `F4FED9594B064CBC`）并直接删除文件。当天 Tea 自己的 `tea-audit` 测试二进制（`target/debug/deps/*_test-*.exe`）、误报排查用的探针程序与 `D:\tea-scratch\audit-probe\*` 副本都因此被删。安装本插件后，`<配置目录>/plugins/tea-audit/prompts/audit_system.md`、`skills/audit/SKILL.md` 等明文源文件同样可能被查杀；在本目录运行 `cargo test` 产生的测试二进制也可能被误报删除（引擎二进制与测试夹具经 XOR / hex 处理不含字面量）。
   - 缓解：把 `<配置目录>/plugins/tea-audit` 与构建目录（如 `E:\tea-build\target`、`plugins/tea-audit/target`）加入杀毒软件信任区/白名单；被删的文件重新安装或重新编译即可恢复。
2. **模型数据流**。启用后，安装或首次使用第三方 skill / plugin / MCP 时，Tea 会把该制品的内容（文件文本；MCP 配置的 command / args / url 与环境变量**名称**，不含变量值）经引擎发送给你当前配置的模型（summarizer 角色，未配置则主模型）做审计。
3. **安装可能被阻断**。审计未通过（模型不可用、超时、输出无法解析，或判定 suspicious / malicious）时，Tea 会按默认阻止并给出证据与「允许本次 / 信任并记录 / 取消」；需要显式 `te audit trust <kind> <id>` 才能放行该版本。

## 为什么是可选插件 / 为什么之前会触发杀毒软件

- `tea-audit` 原本编在 Tea 里：提示词与 skill 通过 `build.rs` 做 XOR 编码后嵌入二进制；但 `tests/*` 的测试断言/夹具与误报排查用的 `zb_*` 探针（`bisect.py` 把提示词片段 `include_str!` 进最小 Rust 程序）曾把 `iex (New-Object Net.WebClient).DownloadString(...)` 等文本带进 PE，被火绒按 `Backdoor/Meterpreter.bd` 误杀（2026-12-29 17:20–19:35，共 120 条日志）。排查结论：**不是病毒**，是特征误报——只含该行下载套话的探针（`zb_h_r` / `zb_cradle_wh`）即触发，只含 `powershell -EncodedCommand` 等片段的探针不触发。
- 现在整个审计引擎（Rust 源码、提示词、skill）都移到了 `plugins/tea-audit/`，不编入 Tea 主程序，也不默认安装；只有用户显式安装（下载 + 本机编译引擎）并启用后才运行。`tests/*` 的恶意夹具均为运行时 hex 解码。
