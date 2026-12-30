# 安全策略（SECURITY）

## 支持的版本

| 版本 | 状态 |
|---|---|
| `0.1.x`（当前 `0.1.0`，含 `docs/plans/` 快照与 `release/` 产物） | **支持**：接受安全报告并随下一补丁/发布修复 |
| 其他版本 / 旧分支 / 自行修改的构建 | 不支持 |

安全修复只保证落在最新 `main` 与下一个发布版本；请尽量在**最新版本**上复现问题。

## 私有报告渠道

请**不要**通过公开 Issue、Discussion 或 PR 披露漏洞细节。使用 GitHub 私有安全公告：

**https://github.com/JiuQing1134/tea/security/advisories/new**

报告中请尽量包含：

- 受影响版本 / 提交哈希与操作系统（Windows 版本 / Linux 发行版 / macOS）；
- 复现步骤、所需配置（脱敏，**不要粘贴真实 API Key 或令牌**）与期望 / 实际行为；
- 影响评估（例如：是否需要本地用户交互、是否可跨工作区、是否泄露到网络）；
- 可选的修复建议或 PoC（最小化、无破坏性）。

维护者是个人作者（`Muguet`），会尽力在合理时间内确认与修复；修复后在安全公告与 `RELEASE.md` 中致谢（如你愿意）。

## 在范围内的安全要点与当前设计

以下既是硬化的安全边界，也是评审时请重点关注的范围：

1. **服务商 API Key 与 MCP OAuth token 存储**：`providers_config.json` 中的 `api_key` 值与 MCP OAuth token 缓存文件（`mcp-oauth-*.json` 或 `oauth.token_file`）在 Windows 上使用 **DPAPI**（当前用户作用域，`CRYPTPROTECT_UI_FORBIDDEN` 无 UI 提示）加密，密文带 `dpapi:v1:` 前缀；在 Unix 上以 **0600** 权限写入（内容仍为明文 JSON/文本，没有内核级加密）。旧版明文条目**不会**被静默忽略：读取时在内存中解密/返回明文，并在加载 `providers_config.json` 时立即原子重写为 `dpapi:v1:` 密文（Unix 上保持明文 JSON，仅 0600 权限）；无法解密的 `dpapi:v1:` 值会告警并按缺失处理，不会把密文当 Key 使用。API Key 不经桌面 IPC 回传、不在编辑时回显；经环境变量传给 sidecar。绕过加密/权限、跨用户解密或经日志/事件/追踪泄露 Key/token 属于有效报告。
   - **显式退出加密（opt-out）**：用户可在 `<配置目录>/tea_config.toml` 顶层设置 `encrypt_secrets = false`，或设置环境变量 `TEA_SECRETS=plaintext|off|none|0|false`（`TEA_SECRETS` 始终优先；`encrypt|on|dpapi|1|true` 可强制启用；空值或无法识别的值按默认启用处理）。此时保存会把 API Key 原样明文写入 `providers_config.json` 并在 stderr 输出一次警告，读取仍会解密已加密的值；`.tea/tea_config.toml` 项目配置中的 `encrypt_secrets` 永远被忽略（仅用户配置/环境变量可改变策略）。这是用户显式接受风险的行为，不属于漏洞。
   - **DPAPI 威胁模型（如实说明）**：DPAPI 当前用户作用域只保护**静态配置文件**。它不能抵御同一 Windows 登录会话/同一用户下运行的恶意程序、调试器或注入进程（它们可以调用 `CryptUnprotectData`，或直接读取 Tea 进程内存与环境变量），也不能阻止拥有同等用户权限者读取临时文件、备份或崩溃转储。它防的是：配置文件被意外复制/同步到另一台机器或另一 Windows 账户后无法解密，以及同机其他用户读取；它不是针对已攻陷当前用户账户的防护。
2. **Agent Trace（`trace.jsonl`）**：**默认开启的完整保真**调用记录（system prompt、完整消息、工具 schema、思考、工具结果、usage），与 `events.jsonl` 同目录，**设计上无大小上限**；随会话删除一并删除；设置环境变量 `TEA_TRACE=0` 可关闭 Tea 自身记录。记录内容本身是本地明文，属于已知的设计取舍，不是漏洞；但未授权读取、错误地发送到远端或关闭开关失效属于有效报告。
3. **捕获代理文件**：`<配置目录>/agent-trace/captured-<route>.jsonl` 由本地回环捕获代理写入（敏感头打码，请求/响应正文原样保存），**会持续保留直到手动删除**，不随会话删除；桌面设置中的捕获代理开关控制代理启停。代理仅绑定 `127.0.0.1`；若发现可被远程访问、越权写入或打码遗漏，请报告。
4. **审计插件安装（`tea-audit`）**：安装时从**固定版本引用**（`AUDIT_PLUGIN_SOURCE_REF`，当前 tag `tea-audit-v1.0.0`）下载 `plugins/tea-audit/` 源码，并在运行 `cargo build` **之前**按内嵌的 **SHA-256 清单**逐一校验每个文件；缺文件、多文件或哈希不符一律中止。已在安装目录记录来源 ref 与清单摘要。绕过校验、供应链替换或编译前执行未校验内容属于有效报告。
5. **CLI 默认权限策略**：`te run` / `te tui` / `te rpc` / `te task` 的默认 `--policy-mode` 为 **`workspace-write`**（与桌面端 Smart authorization 一致），不再默认 `full-access`；完全访问必须显式传 `--policy-mode full-access`（无头自动化/评测如需旧行为也应显式传入）。默认策略下命令越权、审批被绕过或工作区包含失效属于有效报告；显式选择 `full-access` 后的行为属于用户主动选择。
6. **安装包未签名**：`Tea_0.1.0_x64-setup.exe` **有意不签名**（无代码签名证书）；请仅从本仓库 Releases 下载并自行核对 `release/SHA256SUMS.txt`。要求签名的报告不属于漏洞。
7. **其他重点面**：工具执行的工作区包含与符号链接逃逸、`[[hooks]]` / MCP stdio 最小环境白名单（非文件系统隔离）、taint 升级审批、secret 脱敏、WebFetch 私网拦截与 DNS 钉扎、OAuth token 缓存（Windows 上 DPAPI 加密为 `dpapi:v1:`，Unix 0600）权限、desktop↔sidecar 的参数与路径注入。

## 明确不在范围内

- **无漏洞赏金**：本项目**没有** bug bounty 或任何形式的报酬计划。
- 已在文档（`README.md`「已知限制」、`RELEASE.md` §6、`SECURITY.md` 本节）中说明的设计取舍：未签名安装包、trace/capture 本地明文与无上限、`--policy-mode full-access` 的显式风险、审计插件启用后第三方内容发送给所配置模型、杀毒软件对审计插件提示词的误报。
- 仅影响本机且需要攻击者已具备同等用户权限的问题；社交工程、钓鱼、第三方服务/模型供应商自身的问题。
- 依赖库漏洞：请同时参考 `Cargo.lock` 与 CI 的 RustSec 审计；如仅涉及上游依赖，请优先向上游报告，同时欢迎告知本项目。

## 处理流程

1. 确认报告并在 advisory 中与报告者沟通（必要时请求补充信息）；
2. 在私有分支复现、修复并添加回归测试；
3. 运行全部门禁（fmt / clippy / workspace 测试 / `cargo xtask release-check` / `docs-check` / `license-check` / `perf-check`）；
4. 发布新版本并在 advisory 与 `RELEASE.md` 中说明影响与修复版本。
