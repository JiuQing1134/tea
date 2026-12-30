# docs/plans — 计划与设计文档快照

本目录是 Tea 计划 / 状态机 / 需求 / 参考分析的**版本化快照**，于 **2026-12-30** 从作者工作副本（`D:/My agent/*.md`）原样导入，文件名保持不变。它们不属于产品代码，不参与构建，也不由仓库脚本自动修改；仅作为某一时点的设计记录随仓库归档。

## 文件

| 文件 | 内容 | 源文件（导入时） |
|---|---|---|
| [TEA-PLAN.md](TEA-PLAN.md) | 逐轮实现计划、设计决策、验证记录与待办（§1–§44+） | `D:/My agent/TEA-PLAN.md` |
| [TEA-STATE-MACHINES.md](TEA-STATE-MACHINES.md) | 隐式状态机审计目录与显式化决策（S1 / S2+） | `D:/My agent/TEA-STATE-MACHINES.md` |
| [TEA-REQUIREMENTS.md](TEA-REQUIREMENTS.md) | 产品需求与 1–19 条冲突判定 | `D:/My agent/TEA-REQUIREMENTS.md` |
| [HARNESS-ANALYSIS.md](HARNESS-ANALYSIS.md) | 参考 harness / agent 项目对比分析 | `D:/My agent/HARNESS-ANALYSIS.md` |

## 规则

- **只读快照**：请勿在本目录内直接改写内容或修改文件名；需要更新时从作者工作副本重新导入。
- **发布时重新导入**：每次发布（创建 tag / 上传 release 资产）前，把最新工作副本重新 `cp` 到本目录并随 release 文档一起提交，使仓库内的计划快照与该版本源码一致。
- **引用约定**：`README.md` / `RELEASE.md` 的逐轮记录中出现的 `TEA-PLAN.md`、`TEA-STATE-MACHINES.md`、`TEA-REQUIREMENTS.md`、`HARNESS-ANALYSIS.md` 均指本目录下的快照（除非明确写出 `D:/My agent/...` 绝对路径的工作副本）。
- **非规范来源**：当前行为以 `README.md`、`RELEASE.md`、`docs/HELP.md` 与源码为准；快照中较早轮次的计划、数字或界面描述可能已被后续轮次取代，不应作为当前产品能力或测试数量的依据。
- 与 `docs/reports/`（A/B 实测报告归档）和 `docs/AUDIT-REMEDIATION-PLAN.md`（审计修复记录）相互独立；后两者各自维护自己的索引。
