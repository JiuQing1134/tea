# tea-audit — Tea 的安全审计插件（可选，默认不安装）

Tea 的第三方投毒审计门禁（`tea-audit`）现在作为**可选插件**发布在本仓库的 `plugins/tea-audit/` 目录中，**不随 Tea 默认安装**。除非你在 **设置 → Plugins → Security audit plugin** 卡片里亲自点击 **Install audit plugin** 并 **Enable audit**（或手动执行 `te plugins install --name tea-audit` → `te plugins enable tea-audit`），否则这个插件不会安装，审计门禁也不会运行。

## 这个插件做什么

- 在第三方 skill / plugin / MCP 定义**安装时**、**首次使用时**（skill 加载、plugin/mcp 启用）以及**内容哈希变化后**自动审计：
  1. 确定性扫描 A–H 规则（指令劫持 / 数据外泄 / 危险执行 / 隐藏内容 / 越权 / 混淆 / 表里不一 / MCP 配置）；
  2. summarizer 角色模型（未配置时用主模型）按版本化审计提示词 `prompts/audit_system.md` 复核；启用后 `skills/audit/SKILL.md` 作为 `audit` 技能进入模型技能索引；
  3. 结果写入台账 `<配置目录>/audit_config.json`；`safe` 或用户 `te audit trust` 后放行；`suspicious` / `malicious` 阻断并给出原因 + 证据与「允许本次 / 信任并记录 / 取消」。
- 启用后，`te skills/plugins install`、`te mcp add`、`plugin_market` 工具的安装/启用、`skill` 工具首次加载都会经过这道门禁；**未启用时这些门禁全部休眠**：安装/启用直接放行，不审计、不写台账。

## 安装 / 启用 / 停用 / 移除

桌面端：**设置（Settings）→ Plugins → Security audit plugin** 卡片：

1. **Install audit plugin** —— 从 GitHub 仓库 `JiuQing1134/tea` 按需下载 `plugins/tea-audit/`（不 clone 整个仓库，只下载该目录文件）到 `<配置目录>/plugins/tea-audit/`；安装后默认**停用**。
2. **Enable audit** —— 审计门禁开始生效，`audit` 技能进入可用技能列表。
3. 随时可用 **Disable audit** 停用，或 **Remove audit plugin** 移除（删除 `<配置目录>/plugins/tea-audit/` 与启用状态）。

命令行等价：`te plugins install --name tea-audit`（直接从本 GitHub 仓库下载该插件）→ `te plugins enable tea-audit` / `te plugins disable tea-audit` / `te plugins remove tea-audit`。也可以把本仓库作为插件仓库接入：`te sources add JiuQing1134/tea --scope plugins`，然后在插件目录里安装。仓库根目录的 `.claude-plugin/marketplace.json` 声明了指向 `./plugins/tea-audit` 的 `tea-audit` 条目。

## 启用风险（请先阅读）

1. **杀毒软件误报（真实发生过）**。本插件的 `prompts/audit_system.md` 与 `skills/audit/SKILL.md` 为了让审计模型识别恶意行为，包含大量真实攻击命令样例（例如 `iex (New-Object Net.WebClient).DownloadString(...)`、`powershell -EncodedCommand`、`powershell -ExecutionPolicy Bypass -WindowStyle Hidden`、`certutil -decode`、`base64 -d | sh`、`curl ... | sh`、`rm -rf /`、`id_rsa` 等）。这些是**检测用样本文本**，不是可执行恶意代码；但杀毒软件（如 2026-12-29 本机火绒）的启发式特征可能把它们误判为 `Backdoor/Meterpreter.bd`（病毒 ID `F4FED9594B064CBC`）并直接删除文件。当天 Tea 自己的 `tea-audit` 测试二进制（`target/debug/deps/*_test-*.exe`）、误报排查用的探针程序与 `D:\tea-scratch\audit-probe\*` 副本都因此被删。安装本插件后，`<配置目录>/plugins/tea-audit/skills/audit/SKILL.md`、`prompts/audit_system.md` 等文件同样可能被查杀；重新运行 `cargo test -p tea-audit` 时测试二进制也可能再次被误报删除（均为误报，重新编译即可恢复）。
   - 缓解：把 `<配置目录>/plugins/tea-audit` 与 Tea 的构建目录（如 `E:\tea-build\target`）加入杀毒软件信任区/白名单；不要运行这些文件。
2. **模型数据流**。启用后，安装或首次使用第三方 skill / plugin / MCP 时，Tea 会把该制品的内容（文件文本；MCP 配置的 command / args / url 与环境变量**名称**，不含变量值）发送给你当前配置的模型（summarizer 角色，未配置则主模型）做审计。
3. **安装可能被阻断**。审计未通过（模型不可用、超时、输出无法解析，或判定 suspicious / malicious）时，Tea 会按默认阻止并给出证据与「允许本次 / 信任并记录 / 取消」；需要显式 `te audit trust <kind> <id>` 才能放行该版本。
4. 审计台账 `audit_config.json` 与 `te audit ...` 命令仍可单独使用；`te audit scan` 是纯确定性扫描，不需要启用插件。

## 为什么默认不安装 / 为什么之前会触发杀毒软件

- `tea-audit` 原本是 Tea 的核心功能：提示词与 skill 通过 `crates/tea-audit/build.rs` 做 XOR 编码后嵌入二进制（避免 PE 中出现字面量攻击字符串）；但 `crates/tea-audit/tests/*` 的测试断言/夹具与误报排查用的 `zb_*` 探针（`bisect.py` 把提示词片段 `include_str!` 进最小 Rust 程序）仍把 `iex (New-Object Net.WebClient).DownloadString(...)` 等文本带进了 PE，被火绒按 `Backdoor/Meterpreter.bd` 误杀（2026-12-29 17:20–19:35，共 120 条日志）。排查结论：**不是病毒**，是特征误报——只含该行下载套话的探针（`zb_h_r` / `zb_cradle_wh`）即触发，只含 `powershell -EncodedCommand` 等片的探针不触发。
- 现在审计内容改为**可选插件**：`prompts/audit_system.md` 与 `skills/audit/SKILL.md` 的规范源文件放在 `plugins/tea-audit/`（即本目录），不再默认安装；核心二进制仍以 XOR 嵌入保持审计代码路径可用，但**门禁只有在插件安装并启用后才运行**。`crates/tea-audit/tests/*` 中的恶意夹具已改为运行时 hex 解码，不再在测试二进制里嵌入字面量攻击命令。
- 本目录文件：
  - `plugin.json` — 插件清单（`name: tea-audit`、`skills: ["skills/audit"]`）；
  - `skills/audit/SKILL.md` — 审计技能（启用后出现在模型技能索引中）；
  - `prompts/audit_system.md` — 版本化审计系统提示词（`tea-audit/build.rs` 构建时读取并 XOR 嵌入）；
  - `README.md` — 本文件。
