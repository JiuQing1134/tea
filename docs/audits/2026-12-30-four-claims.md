# 四组外部审计结论核查与修复记录（2026-12-30 / 12-31）

审计对象：`D:/My agent/tea` HEAD `814b2aa`（2026-12-30 22:33；核查期间并行会话提交了 `1edb91e`、`c4e67df`，均未改变被核查事实）。
方法：4 路独立只读审计 Agent 逐条**尝试反驳**（对照源码行号、CI YAML、`Cargo.lock`、release 产物实际字节/哈希、GitHub API 状态），主 Agent 逐项复核并决定修复方案；每项修复先比较 3–4 个候选方案再选最优。

## 0. 结论总表

| 组 | 编号 | 断言 | 判定 | 处理 |
|---|---|---|---|---|
| A 性能欠账 | A1 | perf_bench 10 场景全 ignore、只 println、无断言 | **TRUE**（核查时 10 个 `#[ignore]`；修复后新增 2 个场景共 12 个忽略基准 / 15 个受预算标签） | 新增 `xtask perf-check`（release 基准 + `docs/perf/budgets.json` 5×/6× 余量阈值 + 标签严格覆盖校验）、`perf.yml` 每周运行、扩展基准场景 + 非忽略行为/大文件测试 |
| A | A2 | README 性能数字（536 ms / 190 MB / 25 MB）与 round-54 哈希过期 | **TRUE** | 更新为当前实测/当前产物大小（约 41 MiB native / 83 MiB CLI / 33 MiB 安装包）；旧数字明确标注 2026-12-27 历史构建；`TEA_PERF=1` 新实测写入 README/native README/`docs/perf/README.md` |
| A | A3 | 无启动分段、无重绘/帧计数 | **TRUE** | 新 `tea-native/src/perf.rs`：进程→字体→构建→首帧分段、帧计数/耗时；`TEA_PERF=1` 输出 + `ui_snapshot()` 暴露 |
| A | A4 | 编辑器正文无行虚拟化且未实测大文件 | **PARTIAL**（无行虚拟化 TRUE；已有整段 galley 缓存 + 200 KB 空闲基准；gutter/trace/chat/diff 已虚拟化；512 KiB 上限截断只读） | 新增近上限 500 KiB 空闲与 200 KB 键入基准（纳入预算）+ 非忽略大文件截断/只读/帧计数测试；整段缓存设计写入文档；全量行虚拟化列为后续项（改动选择/IME/撤销风险大） |
| B 门禁 | B1 | release-check / tea-eval / CLI smoke / 插件 72 测试不在 CI | **PARTIAL**（tea-eval 24 场景已由库测试 `all_mock_scenarios_pass` 在 CI 运行 → 该子项 **不成立**；插件 72 测试与 fmt/clippy、CLI smoke 确不在 CI → TRUE） | CI 新增 `audit-plugin` 任务（72 测试 + clippy + fmt）、`gate` 任务（docs-check / license-check / cli-smoke）、doctest 步骤；`release-check` 纳入插件测试 |
| B | B2 | release_check 用字符串判失败、无 `--all-targets`、强制 `--offline` | **PARTIAL**（失败主判据本是退出码，字符串匹配是冗余且脆弱的二次判断；`--all-targets`/`--locked` 缺失 TRUE；离线是既定设计） | 重写：解析 `test result:` 真实 passed/failed/ignored 并累计、去掉 `FAILED` 文本启发与硬编码 `0 failed`、加 `--all-targets --locked`、支持 `--online`/`TEA_XTASK_ONLINE=1`、workspace 测试也隔离 `TEA_CONFIG_DIR`、补 fmt/clippy/doc/插件步骤 |
| B | B3 | clippy 仅 ubuntu；Actions 未 SHA pin | **TRUE** | CI 全部 `uses:` 钉 40 位 commit SHA + 版本注释（API 实查）+ dependabot；顶层 `permissions: contents: read`；clippy 在 ubuntu + windows 运行 |
| B | B4 | 无 toolchain pin / deny / 许可门禁 | **PARTIAL**（不内置 `rust-toolchain.toml` 是第 25 项可移植性决议 → 保留；缺许可门禁 TRUE） | CI 工具链钉 `1.101.0`（`dtolnay/rust-toolchain` SHA + `with.toolchain`）；新增离线 `xtask license-check`（`cargo metadata` 解析 657 包、SPDX 允许表 + 3 个有理由的例外、硬拒 GPL/AGPL/LGPL/SSPL，并校验 `plugins/tea-audit/Cargo.toml` 声明许可）；不引入 cargo-deny 外部工具（离线不可验证），`deny.toml` 不添加 |
| C 安全默认 | C1 | API key 明文存 `providers_config.json`，Windows 无 0600 等价 | **TRUE** | Windows DPAPI（`CryptProtectData` raw-dylib，无新依赖，`dpapi:v1:<hex>`，本机当前用户，绝不上云）+ Unix 0600；CLI `te provider list|set|remove`（`--api-key`/stdin/`TEA_API_KEY`）、桌面、手工编辑配置统一走 `tea_host::providers`；**加载即迁移**：读到明文本次可用并立即原子重写为密文；`encrypt_secrets=false` 或 `TEA_SECRETS=plaintext` 可选退出（stderr 警告一次，风险自担）；MCP OAuth token 缓存同样封装；文档写明 DPAPI 威胁模型 honesty（同用户进程可解） |
| C | C2 | trace.jsonl 默认开、无上限、保留完整提示/思考/signature | **BY_DESIGN**（不设缺陷） | 用户明确要求「所有模型调用都记录、不设大小上限、用户发出什么就保存什么」；补充文档说明：`TEA_TRACE=0` 可关、捕获文件位于 `<配置目录>/agent-trace/captured-*.jsonl` 需手动清理 |
| C | C3 | CLI 默认 full-access，桌面默认 workspace-write | **TRUE** | `parse_policy_mode(None)` → `WorkspaceWrite`（与桌面一致）；显式 `--policy-mode full-access` 仍可用并写入帮助/README/HELP；受影响测试补显式参数 |
| C | C4 | 审计插件默认休眠；安装从默认分支拉源码本机 cargo build | **PARTIAL**（默认休眠与「安装时才编译」是用户明确要求；从默认分支拉取无校验属未请求的残余风险 → 修复） | `AUDIT_PLUGIN_SOURCE_REF = "tea-audit-v1.0.0"` 固定 ref；`tea-workspace/build.rs` 编译期生成插件文件 SHA-256 清单；下载后、任何写入前校验文件集合 + 每文件哈希 + 树摘要，失败中止；安装成功写 `INSTALL.json`（source_ref / manifest_sha256 / file_count / verified / installed_at_unix）；本地 `TEA_AUDIT_PLUGIN_PATH` 保持受信本地源 |
| C | C5 | 安装包未签名、release/ 未入库；核查窗口安装包大小变两次；RELEASE §54 仍记旧哈希 | **PARTIAL / 部分 FALSE**：未签名与 `release/` 不入库是明确设计（BY_DESIGN）；`11,665,441 B` 是 makensis 写文件的中间态，并非“另一个安装包”；真实问题是本地 `release/` 在 round-55 重建为 34,666,574 B 而文档/Release 仍描述 32,561,348 B（GitHub v0.1.0 仍为后者） | `package-installer` 生成 `release/BUILD-INFO.json`（commit / dirty / 每产物字节与 sha256）+ 新 `xtask release-verify` 校验；文档区分「已发布 v0.1.0（round 54 产物）」与「当前本地构建」；本次修复后重新构建并记录 |
| D 治理 | D1 | 无 CONTRIBUTING / SECURITY / AGENTS / GLOSSARY | **TRUE** | 新增 4 份根文档并链接入 README §文档 |
| D | D2 | README 只列 24/31 个 crate | **TRUE** | 补齐 7 个缺失 crate（tea-bus / tea-cua / tea-layout / tea-market / tea-ptc / tea-search / tea-team）；`xtask docs-check` 强校验 README 结构块首 token 集合 == `crates/` |
| D | D3 | 测试数 1481/205 与 1651/234 并存；eval 写 22 实为 24；报告写 7 实为 9 | **PARTIAL**：测试数矛盾 TRUE（均为过期快照，且 round 55 未写 repo 记录）；eval 22→24 TRUE；报告 7→9 属于 README 文档栏（`docs/reports/README.md` 本身已正确索引 9 份） | 当前面向读者的构建注释不再写死用例数；README 两处改 24 个 mock 场景并由 `docs-check` 对照 `tea-eval::SCENARIO_COUNT`；README 文档栏列全 9 份报告并由 `docs-check` 校验；dated 历史轮次记录保持快照 |
| D | D4 | rustfmt.toml 注释称 CI 不强制，clippy.toml 称 advisory，与 ci.yml 矛盾 | **TRUE** | 两处注释改为「CI 强制」（`cargo fmt --all -- --check`；clippy ubuntu+windows `-D warnings`）；`docs-check` 防回归 |
| D | D5 | TEA-PLAN.md / TEA-STATE-MACHINES.md 在仓库外、不受 git 版本化 | **TRUE** | 4 份计划/分析文档快照入 `docs/plans/`（TEA-PLAN / TEA-STATE-MACHINES / TEA-REQUIREMENTS / HARNESS-ANALYSIS + README 说明来源与同步约定）；README 文档栏列出 |
| D | D6 | 巨型文件 kernel.rs 12,054 / app.rs 7,943 / ui_tests.rs 6,021 | **TRUE**（且 kernel.rs 54% 是内联测试） | 无损拆分：kernel 测试 → `kernel_tests.rs`（`#[path]`，kernel.rs 12,054→5,553 行）；app 内联测试 → `app_tests.rs`（7,943→7,740）；ui_tests.rs → `ui_tests/` 目录模块（mod.rs + 11 功能子模块），测试名/数量不变；`run_loop_inner` 与 `impl NativeApp` 的进一步按领域拆分列入后续计划（需在并行会话空闲窗口做） |

## 1. 明确「不成立 / 非缺陷」的条目（不修，记录理由）

1. **“tea-eval 不在 CI”** — 不成立：`crates/tea-eval/src/lib.rs` 的 `all_mock_scenarios_pass`（断言 `SCENARIO_COUNT = 24` 且全过）随 workspace 库测试在 CI 的 `cargo test --workspace --all-targets --locked` 中运行。
2. **“release_check 用字符串匹配判失败、漏掉编译错误”** — 不成立：`run_cargo` 以子进程退出码判定失败并 `?` 传播；字符串检查只是冗余的二次判断（本次改为解析 `test result:` 计数，误报反而更少）。
3. **“trace.jsonl 默认开、无上限、保留完整提示/thinking/signature”** — 设计如此（BY_DESIGN）：用户明确要求记录所有模型调用、不设上限、用户发什么就保存什么；已补充说明 `TEA_TRACE=0` 与捕获文件位置/清理方式。
4. **“安装包未签名 / release/ 不入库”** — 设计如此（BY_DESIGN）：用户明确放弃证书签名；构建产物不入 git，仅以 GitHub Release + `SHA256SUMS.txt`/`BUILD-INFO.json` 追溯。
5. **“安装包在核查窗口变了两次（32,561,348 → 11,665,441 → 34,666,574）”** — `11,665,441 B` 是 `makensis` 重建时写出中的临时文件大小，不是第二个发布产物；真实变化只有 round-54（已发布 v0.1.0）→ round-55 本地重建（未发布）。
6. **“无 rust-toolchain.toml 是缺陷”** — 部分是刻意设计（第 25 项 P2-1：避免仓库内置机器相关工具链路径）；修复方式是 CI 工具链钉版本（1.101.0）而不是恢复仓库 `rust-toolchain.toml`。

## 2. 修复方案取舍（摘要）

- **A 性能门禁**：候选 = ①非忽略结构断言 ②`xtask perf-check` release 预算门禁 ③仅夜间记录 ④只写文档。选 ②+①组合：`perf-check` 用 5×中位数/6×p90 的宽松阈值防回归（不以绝对 SLA 惩罚共享 runner），`perf.yml` 每周跑；同时加非忽略的大文件/计数器测试保证 PR 有基本保护。不把 10 个 `#[ignore]` 基准改成普通测试（会显著拖慢 `cargo test`）。
- **A4 编辑器**：候选 = ①增量单 galley（脏区间重排）②真正按行虚拟化（重写光标/选区/IME/撤销）③先测后改 ④降上限。选 ③：新增 500 KiB 空闲/200 KB 键入基准 + 大文件截断/只读/帧计数测试并在文档写明「正文为整段缓存 galley、上限 512 KiB 截断只读、gutter/trace/chat/diff 已虚拟化」；不贸然重写编辑核心，虚拟化列为后续增强。
- **B 门禁**：候选 = ①在 CI 跑整套 `release-check`（与矩阵测试重复 ~10 分钟）②CI 保持原生步骤 + 把 release-check 独有检查拆成 `docs-check`/`license-check`/`cli-smoke` 子命令由 CI `gate` 任务运行 ③只文档。选 ②：无双份测试、职责清晰；`release-check` 本地一键包含全部（含插件与 fmt/clippy）。
- **B4 许可门禁**：候选 = ①cargo-deny 外部二进制（联网装工具、离线不可验证、管不了自定义 `LicenseRef-MITNC-1.0-NC`）②离线 `xtask license-check` ③只文档。选 ②：纯 Rust、离线可跑、进 CI；外部 626 crate 全量扫描（15 个宽松 SPDX 允许 + `LLVM-exception` + 3 个写明理由的例外），并强制工作区与插件声明许可（插件补 `license = "LicenseRef-MITNC-1.0-NC"`）。
- **C1 加密**：候选 = ①DPAPI（Windows 原生、无新依赖）②keyring crate（需联网加依赖）③仅 ACL/0600 ④只文档。选 ①+文件权限：不新增依赖、不改协议、可离线测试；同时新增 CLI `te provider` 与加载即迁移满足「任何入口输入，加载一次后配置文件只显示密文」；保留 `encrypt_secrets=false`/`TEA_SECRETS=plaintext` 退出选项并警告。**诚实边界**：DPAPI 的「不可破解」＝离开本机当前 Windows 用户无法解密、Tea 不存储主密钥、不上云；但同用户权限下运行的进程可调用系统解密——若需抵抗同用户恶意进程，需每次输入主口令的 Argon2id+AEAD 方案（当前 lockfile 无该类 crate，列为后续可选增强）。
- **C4 插件供应链**：候选 = ①固定 commit/tag + 编译期内嵌 SHA-256 清单校验 ②发布预编译签名二进制 ③仅打 tag 不校验 ④只文档。选 ①：改动局限 `tea-workspace`，无需新发布流程，防止默认分支漂移与文件替换；本地 `TEA_AUDIT_PLUGIN_PATH` 仍为受信开发路径（记录 `verified=false`）。
- **D5 文档版本化**：候选 = ①快照入 `docs/plans/` ②xtask 同步检查 ③只入库 STATE-MACHINES ④只文档。选 ①：不改用户「在 `D:/My agent/` 维护工作副本」的习惯，同时仓库内可追溯；发布时同步快照写入 CONTRIBUTING 清单。
- **D6 巨型文件**：选低风险纯移动（`#[path]` 模块拆分，测试名与数量不变，参照既有 `server_tests.rs` 先例）；`impl NativeApp` 按特性拆分留到并行会话空闲窗口，避免冲突与行为回归。

## 3. 验证与遗留

- 见 `RELEASE.md` 本轮记录与最终 `cargo xtask release-check` 输出；`cargo xtask docs-check`、`license-check`、`perf-check`、`release-verify` 均作为常设门禁。
- 遗留/后续：编辑器按行虚拟化；`impl NativeApp` 领域拆分；`run_loop_inner` 子步骤拆分；主口令级（Argon2id+AEAD）可选加密；ACP 捕获代理；`TEA-PLAN.md` 工作副本与 `docs/plans/` 快照在每次发布时同步。
