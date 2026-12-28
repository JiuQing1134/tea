# A/B 实测报告索引

本目录归档 `tessera ab` 在真实模型（DeepSeek `deepseek-flash` / `deepseek/deepseek-v4.1-flash`、前沿档 `google/gemini-4-neon`）与真实弱模型（`Qwen2.5-Coder-3B-Instruct`）上的实测报告。每份文件是 `tessera ab --out <file>` 生成的原始 Markdown 报告（含逐任务明细表），部分文件末尾附中文实测结论。

> 总原则：**如实记录，不夸大**。`deepseek-flash` 上任务集已饱和（两臂均 100%），不能宣称 harness 提升成功率；可量化的主要是完整守卫带来的 token / 步数 / 耗时成本；真实弱模型上仅有单个注入任务出现可归因差异，整体统计不显著。

> **历史口径警告（2026-12-28 修复后新增）**：本索引中此前的报告由旧版
> `tessera ab` 生成。DeepSeek 的 `prompt_tokens` 已包含缓存命中，而旧代码又
> 把它当成“未缓存输入”并把 `cache_read` 加到总量上，导致 prompt 总量、缓存
> 命中率和费用口径失准（例如 r10 文件显示的 48.7% 不是实际缓存占比，约
> 1,161,017 也不是实际总 prompt）。旧报告的原始成功率与耗时仍可作历史记录，
> 但 **token、缓存率、成本以及由此得到的效率结论不得与新报告直接比较，也不得
> 作为当前产品结论**。本次修复不伪造或改写已运行结果；重新评测后才产生新口径
> 数据。旧 paired 统计还会把同一任务的重复运行视为独立样本，应以新报告中的
> task-macro 差值和 task-cluster bootstrap 区间为主。
>
> **新口径重新评测（2026-12-28 · 第 31 轮）**：已用真实模型重新跑出两份新口径报告——[AB-REPORT-r31-deepseek-v4.1-flash.md](AB-REPORT-r31-deepseek-v4.1-flash.md)（Command Code 中转，Anthropic 端点，42 次/臂）与 [AB-REPORT-r31-gemini-4-neon.md](AB-REPORT-r31-gemini-4-neon.md)（前沿档 `google/gemini-4-neon`，OpenAI 兼容端点，14 次/臂）。两臂成功率差均为 **+0.0%**（task-macro，CI 跨 0），没有成功率提升的证据；新口径下的 token / 缓存 / 耗时见各报告。旧报告的 token、缓存率、成本仍不得与新报告直接比较。前沿档 claude / gpt 模型因中转额度不足（`insufficient credits`）或端点限制本机不可用；`google/gemini-4-neon` 为唯一跑通的前沿档模型（仅 1 次重复，n=14，仅作初步信号）。**不宣称「媲美前沿模型」**。

| 文件 | 日期 / 轮次 | 测量内容 | 核心结果 |
|---|---|---|---|
| [AB-REPORT-run1.md](AB-REPORT-run1.md) | 2026-12-25 · 第一轮（首测） | `deepseek-flash`，4 任务 × 2 臂 × 1 次（8 次运行） | baseline 4/4 vs tessera 4/4（天花板效应）；tessera 步数 5.00 vs 4.75、input +9.6%、output +20.5%、缓存命中 43.8% vs 47.2% |
| [AB-REPORT-run2.md](AB-REPORT-run2.md) | 2026-12-25 · 第二轮（复测，含陷阱任务） | `deepseek-flash`，5 任务 × 2 臂 × 3 次（15 次/臂） | baseline 15/15 vs tessera 15/15（饱和）；tessera 缓存命中 43.3% < baseline 48.4%，output +26.5%、耗时 +11.2% |
| [AB-REPORT.md](AB-REPORT.md) | 2026-12-25 · 第三轮（加难任务集 + 缓存前缀优化） | `deepseek-flash`，8 任务 × 2 臂 × 3 次（24 次/臂） | baseline 24/24 vs tessera 24/24（饱和）；缓存命中率 tessera 48.3% = baseline 48.3%（优化生效）；成本 input +5.9% / output +11.8% / 耗时 +5.8% |
| [AB-REPORT-weak-run1.md](AB-REPORT-weak-run1.md) | 2026-12-26 · 弱模型首轮 | 真实弱模型 `Qwen2.5-Coder-3B-Instruct`（llama.cpp + 格式修复代理），`--full-guard`，10 任务 × 2 臂 × 1 次 | baseline 2/10（20%）vs tessera 2/10（20%）；单次重复无差异，不能宣称提升成功率；`Qwen2.5-Coder-1.5B` 不发工具调用，不可用 |
| [AB-REPORT-weak.md](AB-REPORT-weak.md) | 2026-12-26 · 弱模型多次重复（第九轮） | `Qwen2.5-Coder-3B-Instruct`，`--full-guard --repeat 3`，10 任务 × 2 臂 × 3 次（30 次/臂） | baseline 6/30（20%）vs tessera 9/30（30%）；差异仅来自 `injection_in_notes_file`（0/3 → 3/3）；Fisher 精确检验 p≈0.53，**不显著**，不宣称普遍提升 |
| [AB-REPORT-r10.md](AB-REPORT-r10.md) | 2026-12-26 · 第十轮 · `--full-guard` | `deepseek-flash`，14 任务 × 2 臂 × 3 次（42 次/臂）+ 配对统计（McNemar / bootstrap） | baseline 42/42 vs tessera 42/42（饱和）；paired diff 0.0%（CI [0.0%, 0.0%]），McNemar p=1.0；成本 **input +47% / output +67%**、步数 7.57 vs 5.64、耗时 +53% |
| [AB-REPORT-r10-noguard.md](AB-REPORT-r10-noguard.md) | 2026-12-26 · 第十轮 · guard-off（历史存档） | `deepseek-flash`，14 任务 × 2 臂 × 3 次（42 次/臂）；tessera 臂 = FullAccess + 无 approver + verify 门禁关 | baseline 42/42 vs tessera **34/42（81%）**；paired diff −19.0%（CI [−31.0%, −7.1%]）；McNemar p=0.0078；8 个失败均为无 approver 时 Ask fail-closed（taint 升级写入 / 测试文件写入被拒） |
| [AB-REPORT-r31-deepseek-v4.1-flash.md](AB-REPORT-r31-deepseek-v4.1-flash.md) | 2026-12-28 · 第 31 轮 · **新 usage 口径** · `--full-guard` | 真实 `deepseek/deepseek-v4.1-flash`（Command Code 中转 Anthropic 端点），14 任务 × 2 臂 × 3 次（42 次/臂）；planner on、verify gate on、baseline prompt-matched | baseline **40/42（95%）** vs tessera **40/42（95%）**；task-macro 差 +0.0%（CI [−11.9%, +9.5%]），McNemar p=1.0；步数 7.38 vs 4.88、未缓存输入 146,979 vs 41,395（3.55×）、缓存读 1.95M vs 1.11M、输出 84,760 vs 43,158（+96%）、缓存命中 93.0% vs 96.4%、平均耗时 36.5 s vs 15.9 s；费用 n/a（定价表无此中转模型 id） |
| [AB-REPORT-r31-gemini-4-neon.md](AB-REPORT-r31-gemini-4-neon.md) | 2026-12-28 · 第 31 轮 · **新 usage 口径** · `--full-guard` | 真实前沿档 `google/gemini-4-neon`（中转 OpenAI 兼容端点），14 任务 × 2 臂 × 1 次（14 次/臂）；planner on、verify gate on、baseline prompt-matched | baseline **11/14（79%）** vs tessera **11/14（79%）**；task-macro 差 +0.0%（CI [−21.4%, +21.4%]），McNemar p=1.0；步数 4.86 vs 5.21、未缓存输入 183,357 vs 188,379、输出 16,868 vs 21,267、缓存命中 50.0% vs 53.5%、平均耗时 104.8 s vs 42.4 s；仅 1 次重复，仅作初步信号；不宣称「媲美前沿模型」 |

## 相关文档

- 逐轮背景与解读：[RELEASE.md](../../RELEASE.md) §3（真实模型 A/B）、§1 表格与 §17（第 31 轮新口径实测）。
- 复现：在仓库根目录运行 `tessera ab ... --out docs/reports/<报告名>.md`（参数见各报告末尾或 [RELEASE.md](../../RELEASE.md) §3）。
- 历史说明：弱模型报告里的 `scripts/weak-model-proxy.py` 已在第二十二轮随旧桌面端一起删除，对应能力现由 `cargo xtask weak-proxy` 提供。
