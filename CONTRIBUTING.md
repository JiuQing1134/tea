# 参与贡献 Tea

感谢愿意改进 Tea。仓库只含 Rust 代码（加少量构建/清单文件），提交流程全部由 `cargo xtask`（`crates/tea-xtask`）承担。开始前请先阅读 [README.md](README.md)、[AGENTS.md](AGENTS.md) 与 [docs/HELP.md](docs/HELP.md)。

## 仓库规则

- **纯 Rust**：不得向仓库添加 shell / PowerShell / Python / JavaScript / TypeScript 脚本（`.sh`、`.ps1`、`.py`、`.js`、`.mjs`、`.ts` 等）；开发者与 CI 任务一律用 `cargo xtask` 的 Rust 子命令实现。
- **不提交产物**：不要编辑或提交 `target/`、`release/`（发布资产由维护者用 `cargo xtask package-installer` 生成并单独提交）以及本机配置（`$CARGO_HOME`、`TEA_CONFIG_DIR`、`.tea/`）。
- **单一事实来源**：桌面端 UI 布局与功能写在 `README.md` 的「桌面端 IDE」一节；`crates/tea-native/README.md` 只记 crate 结构、构建与实测；逐轮变更记 `RELEASE.md`；计划快照在 `docs/plans/`。
- **文档同步**：改动 CLI 参数、事件、配置项或限制时，同步更新 `README.md`、`RELEASE.md`、`docs/HELP.md`（中英两段都要改）与 `crates/tea-native/README.md`。
- **小步提交**：每次提交聚焦一个主题，提交信息写清「改了什么 / 为什么 / 如何验证」。

## 本地构建（离线）

作者机器（Windows 11 + Git Bash + GNU 工具链）的标准用法：

```bash
cd "D:/My agent/tea"
export PATH="/c/rust-dlltool:/c/rust-gnu/bin:$PATH"
cargo build --release -p tea-cli --offline
cargo build --release -p tea-native --offline
```

- 其他平台/工具链（stable MSVC 或 GNU）直接 `cargo build --offline` 即可；机器相关路径只放在用户级 `$CARGO_HOME/config.toml`，不要写进仓库。
- 依赖已在本机 Cargo 缓存时始终带 `--offline`；新增或升级依赖后，由维护者更新并提交 `Cargo.lock`（CI 使用 `--locked` 校验）。
- 本机编译目录与产物目录按规则 C12：在 E 盘编译（`target-dir = E:/tea-build/target`），产物复制到 D 盘（`release/`、`D:\Applications\Tea`）。

## 提交前门禁

在仓库根目录依次运行（全部通过才可提交）：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace --offline
cargo xtask release-check      # 离线发布门禁：workspace 测试 / eval / CLI 冒烟 / 原生 UI 测试
cargo xtask docs-check         # 文档漂移检查：crate 清单、报告清单、计数与失效链接
cargo xtask license-check      # LICENSE 头部 / SPDX 标识与源码许可声明
cargo xtask perf-check         # 性能门禁：release 跑 perf_bench，按 docs/perf/budgets.json（5×中位数/6×p90 余量）强制预算并校验标签全覆盖
```

- 格式化与 clippy 必须零告警（`rustfmt.toml` 与 `clippy.toml` 的阈值在 CI ubuntu/windows 上以 `-D warnings` 强制）。
- 可选安全审计插件的测试独立于主 workspace，需单独运行：

```bash
cargo test --manifest-path plugins/tea-audit/Cargo.toml --locked
```

（本机依赖已缓存时可加 `--offline`；插件有独立 `Cargo.lock` 与 `[workspace]`。）

## 提交作者约定

- 本项目**单一作者**：所有提交作者固定为 `Muguet`（与仓库历史一致，不混入其他作者身份）。
- 不添加 `Co-authored-by:`、`Signed-off-by:` 等额外作者/协作者 trailer，也不使用机器人或脚本代提交身份。

## 发布清单（维护者）

1. 若 `plugins/tea-audit/` 有任何改动：递增 `AUDIT_PLUGIN_SOURCE_REF` 标签（如 `tea-audit-v1.0.0` → `tea-audit-v1.0.1`），并**创建、推送**该 tag（安装器按固定 ref 下载并校验内嵌 SHA-256 清单）；未改动则保持原 tag 不变。
2. 运行 `cargo xtask package-installer` 生成本机安装包、`release/` 可执行文件与 `SHA256SUMS.txt`。
3. 运行 `cargo xtask release-verify` 核对产物哈希、安装冒烟与 release 资产一致性。
4. 更新 `docs/plans/` 快照：把 `D:/My agent/` 下的 `TEA-PLAN.md`、`TEA-STATE-MACHINES.md`、`TEA-REQUIREMENTS.md`、`HARNESS-ANALYSIS.md` 重新复制到 `docs/plans/`（同名），保持本目录只读快照语义。
5. 更新发布文档：`README.md`、`RELEASE.md`（新增本轮记录与顶部现状）、`docs/HELP.md`（中英）、`crates/tea-native/README.md`，并核对 `release/SHA256SUMS.txt` 与 GitHub Release 资产。
6. 推送提交与 tag 前确认 `git status` 干净、单作者 `Muguet`、未提交 `target/` 或本机配置。
