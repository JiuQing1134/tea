# Tea 性能与正确性审计问题修复记录（2026-12-31）

> 状态：计划内修复、格式化、Clippy（`-D warnings`）、全目标 `cargo check` 与行为/属性回归测试已完成并全绿（见 §8）；按用户约定未运行性能基准或对比实验，未实现项见 §9。**续作 Phase 7–10 见 §12**（辅助用量合并、删除租约协议、写工具全临界区阻塞、单字符索引搜索、全量门禁与 README/RELEASE 同步已完成；§9 中第 2/6/9/10/12 条已随之完成）。  
> 任务约束：用户明确要求「先做好计划、参考 skills 工程方法、修复后严格记录改了什么、暂时不做测试对比实验/性能对比实验」。  
> 本轮**没有**运行 `cargo xtask perf-check`、release benchmark、修复前后性能对比实验或真实付费模型 A/B；只运行了编译检查、Clippy 和确定性行为/属性/回归测试。

## 1. 基线、并行会话边界与未触碰项

### 1.1 Git 基线变化（如实记录）

- 任务开始基线：分支 `main`，HEAD `3a6dcb3`。
- 任务执行期间，外部并行会话将 HEAD 推进为 `9a5ff8a`（`Add six-language license agreement page to the Windows installer...`），提交了 `README.md`、`RELEASE.md`、`crates/tea-xtask/src/{main.rs,props_xtask.rs,installer_license.rs}` 和安装器多语言文本资产。这些不是本任务的提交或改动；本任务没有执行 `git add`、`git commit`、`git push`、`git tag`、`git reset`、`git checkout` 或 `git clean`。
- 外部并行会话在本轮结束时仍未提交、且本任务**刻意未编辑**的文件：
  - `crates/tea-native/src/ui/mod.rs`
  - `crates/tea-native/src/ui/overlays.rs`
  - `crates/tea-native/src/ui_tests/settings.rs`
- 为避免触发 `cargo fmt --all` 重排上述外部脏文件，本轮只对任务自身修改的叶子 `.rs` 文件逐个运行 `rustfmt --edition 2021 --config-path rustfmt.toml`。
- `.tea/.planning/2026-12-31-tea-audit-remediation-2026-12-31/` 下的计划、发现和进度文件被 `.gitignore` 忽略，但已按 `planning-with-files` 要求维护并用 `check-complete.ps1 -Validate` 校验格式。

### 1.2 行为兼容与明确未做清单的总原则

- 不把「缓解」写成「根治」；未实现的架构项集中在 §9 单列，绝不宣称已修。
- 安全、权限、read-before-write、路径包含、symlink 拒绝、持久化失败 fail-closed、INV-R-08 原始 `EventLog` 多句柄 seq 唯一性、LSP BUG-120/121/122/123 行为契约均有原测试保护；不通过删除/跳过测试来消除失败。
- 对确属需求变化的测试预期（verifier `max_output_tokens` 800→2048、`GlobTool` walk cap 语义、perf budget 阈值）只同步参考模型或断言，并新增针对新语义的独立回归测试；保留其余原断言不变。

## 2. 调用的 Skills 与工程方法

本轮实际读取并采用了以下 skills（未启动子 agent）：

1. **`rust-master`**（及 `async-concurrency-errors.md`、`ownership-and-api.md`、`performance-testing-cargo.md`、`review-checklist.md`）
   - 先查工作区事实、CI 实际门禁、Cargo feature/lock 依赖与外部并行脏文件，再改代码。
   - 对 Tokio 阻塞、锁跨 await、future 取消安全、trait 向后兼容、Windows 文件句柄/锁行为按具体所有权模型处理。
   - 构建环境统一使用 GNU 工具链 PATH、`--offline --locked`（仅首次给 `tea-tools` 加 `ignore` 时先不带 `--locked` 更新本地 lock 条目）以及隔离的 `TEA_CONFIG_DIR`；避免不同包 feature 集交替测试造成反复重编。
2. **`planning-with-files`**
   - 编码前初始化并校验 `task_plan.md` / `findings.md` / `progress.md`；每阶段记录动作、命令、失败原因与下一步，格式经 `check-complete.ps1 -Validate` 验证。
3. **pstack 工程方法**
   - `architect`：先比较 Shape A（散点修补）与 Shape B（边界单一所有权与类型契约），选 Shape B。
   - `principle-fix-root-causes`：修复 `Value` DOM、逐事件全量 replay、锁错位、串行 await 等根因，而不是调大超时掩盖症状。
   - `principle-boundary-discipline` / `principle-type-system-discipline`：把执行租约、spec 快照、`UsageCallback`、LSP `(uri, version, items)` 和 generation 收敛在边界类型上。
   - `principle-sequence-verifiable-units`：按 EventLog/Bus → LLM/计量/Verifier → 工具/LSP → 搜索/UI/门禁 的小切片推进。
   - `principle-test-behavior-not-implementation` / `principle-prove-it-works`：用真实 socket 关闭、子 agent 嵌套深度、慢 LSP 与下一次模型请求重叠、版本化 clean 批次、跨句柄缓存/撕裂尾部等行为断言验证，不靠内部调用次数自证。
   - 遵守 pstack 的 `docs/harness/claude-code.md` 适配约束，未伪造子 agent 调度。

## 3. 总体修复结果一览

| 审计问题域 | 状态 | 核心变化 |
|---|---|---|
| 同一 session 多个 Runner 并发执行、replay 与活跃写者竞争 | 已实现并有测试（过程中发现并修掉目录锁误用、租约夺取 `.writer.lock` 两个二级 bug） | 新增按日志文件路径隔离、真正非阻塞的 `<log>.session.lock` 执行租约；Runner 在任何恢复/Team/Bus/模型/工具副作用前获取；`replay` 读/修尾部期间持同一按文件租约；目录 `.writer.lock` 原生命周期与 `sessions delete` 兼容逻辑保持不变。 |
| `EventLog` 每条事件多次元数据/尾行 O(n²) 扫描、Runner 逐事件 fsync 放大 | 已实现并有测试 | 复用已打开句柄、按已知文件长度跳过未变化尾解析、`VecDeque` 反向块扫描大尾行；公开 `emit` 默认仍立即 fsync，Runner 非 PTC turn 使用延迟 `sync_data` + 明确耐久屏障，PTC 仍立即 fsync。 |
| Bus / Team 每次写操作全量 replay（O(n²)）、peer 两次事务、撕裂尾部与缓存一致性 | 已实现并有测试 | 共享增量 projection/board cache，锁内按 offset/长度/mtime 校验增量应用，失败回退全量 replay；提交前修复撕裂尾；`Bus::observe_peer` 单事务一次 fsync；写盘成功后的缓存更新异常绝不向调用方返回假 Err。 |
| 静态锁/trace append map 无限增长、Runner `data.clone()`、未命中脱敏复制、注入检测全文分配、重复全量扫描 | 已实现并有测试 | `APPEND_LOCKS` 和 trace 目录锁改 `Weak` + 上限清理，trace append 缓存加 60s 空闲清理/256 LRU 上限；统一 `emit_to_sinks` 按需 clone；`redact_secrets_cow` 未命中借用；注入扫描 `char_indices` 零全文分配；taint 反向就近查找、图片块直接结构匹配。 |
| SSE 接收端 drop 不关上游 socket、planner/verifier/summarizer 不可取消或漏账、verifier 超时当内容拒绝重跑、SSE O(n²) 与逐 token DOM、HTTP keepalive 10s | 已实现并有测试 | `tx.closed()` 退出 producer；keepalive 90s；reqwest `http2` feature；SSE 游标单次 drain + 无尾换行 flush；`Cow` 线协议解析；`UsageCallback` 到即入账；`verify_with_cancel` 区分基础设施失败与内容拒绝；外层超时/Err 发 `verifier/unavailable` 并单次 `RunOutcome::Error`，用户主动取消仍走 `finish_cancelled`。 |
| Planner 默认全开、辅助 token 重复/漏算、A/B 顺序固定偏差、A/B 不暴露辅助调用 | 已实现并有测试 | 产品入口 `plan_first` 默认改显式 opt-in（显式 `true` 不变）；`aux_model/started` + 带 `role` 的 `usage/reported`；子树聚合规则统一；A/B pair 内 AB/BA 交叉并新增 `aux_model_calls`/`avg_aux_model_calls`。 |
| `ToolRegistry` 每步调 `spec()`/重算 token、parallel-safe 工具被 `join_all` 同任务串行、同步 FS/文件锁阻塞 Tokio worker | 已实现并有测试 | 注册表内缓存排序后的 spec 快照与精确 token 估算，注册/注销失效；连续 parallel-safe 组用 `Semaphore(2..16)` + `tokio::spawn` 并发、按原顺序收结果；Grep/Glob/Read 放 `spawn_blocking`，写锁异步获取，`apply_patch` 规划与应用整体 `spawn_blocking`。 |
| Glob/Grep 不读 `.gitignore`、非匹配文件挤占 walk cap、Grep 串行读全文、Read 全文 String + 全行 Vec 内存放大 | 已实现并有测试（Glob cap 契约明确调整） | `ignore` walker（`require_git(false)`、跳过 vendor/.git/symlink、`.gitignore`）；Glob 遍历时过滤且对排序后匹配集截取确定子集；Grep 有界文件大小、最多 8 线程分块并行扫描且严格按排序文件顺序合并、精确 cap 不误报；Read 64KiB 流式哈希/UTF-8 校验/行计数，只保留窗口行每行前 8KiB。 |
| LSP clean 等 4s、每次 detect 1.5s 进程探测、Runner 同步等 LSP 阻塞下一模型请求 | 已实现并有测试 | `publishDiagnostics.version` 保留与匹配（匹配 clean 以 `min(quiet,200ms)` settle，无 version 保留 BUG-122 `empty_quiet_ms`）；`LspSpec` 60s 探测缓存但每次返回独立 server session；Runner generation worker 给快速诊断 25ms 窗口、慢诊断后台重叠模型请求，turn 末最多再等 2s，最终 refresh 包 2s timeout，RAII abort。 |
| 搜索 posting 对象膨胀、重复 sync/segment 校验、无候选 session 仍 flatten、RPC 每次重开索引且在命令循环 await | 已实现核心部分并有测试（磁盘格式仍为 JSON 帧，见 §9） | postings 改去重排序 `Vec<u32>`，manifest v2 触发重建；`SegmentStamp` 指纹缓存避免未变化 sync 重复全量解码；候选为空先跳过再 `flatten_docs`；RPC 持有长驻 `SessionSearch`、去掉显式重复 `sync`，搜索任务 `spawn`+`spawn_blocking` 异步回包不阻塞 Stop/审批，错误仍回退 `scan_search`。 |
| Trace append cache/冷 seq 扫描、Trace 冷过滤每 record 重复完整 search、UI 未变化全量重读、编辑器分栏互相驱逐、性能预算下限过松 | 已实现核心部分并有测试（见各限定） | `TraceLog::open`/冷 append 流式逐行扫描 seq；`TraceSearchQuery` 预 lowercase + memchr 稀有字节锚点零分配匹配与短路；native 以 `(path,len,mtime_ms)` 跳过未变化重读（含空文件与清空时 version 正确失效）；编辑器改为最多 16 个文件的 LRU cache pool；预算收紧约 3×median/2.5×p90、下限 0.75/1ms，PR 触发 perf workflow。 |
## 4. 严格逐项修改记录（文件与行为前后对照）

### 4.1 会话日志、租约、耐久屏障与 Runner 热路径

#### `crates/tea-protocol/src/event.rs`
- **追加锁与尾行扫描**：`APPEND_LOCKS` 改存 `Weak`（`len > 512` 清理失效项），`lock_key` 预计算；缓存 `file_handle` 与 `known_file_len`，文件长度未变时跳过重解析尾行 JSON；`last_persisted_seq` 用 `VecDeque` 反向块扫描（大尾行组装至多一次，O(bytes) 而非前缀复制 O(n²)）；文件长度变化才在文件 OS 锁内重算尾部 `seq`；每次显式 `unlock`，写/同步/解锁错误都写 sticky `write_error`。
- **惰性构造契约保留**：`with_file` / `set_file` 只对**已存在且可读写打开的普通文件**预开句柄；目标不存在或是目录时不提前失败、不提前 `create` 目标日志，仍在第一次 `emit` 失败并置 `write_error`（修掉了本轮中途一度引入的 `with_file` 提前 Err 回归）。惰性打开后 `known_file_len=0`，确保已有非空文件在锁内先扫尾 `seq` 再追加。
- **fsync 模式**：新增 `set_deferred_sync(bool)`、`sync_pending()`。公开 `emit` 默认 `defer_sync=false` 逐条 `sync_data()`；deferred 时字节立即写文件并标 `pending_sync`，`sync_pending` 失败写 sticky `write_error`。
- **目录 writer lock 与按文件执行租约分离**：
  - 保留原 `<dir>/.writer.lock`（2s best-effort 获取、EventLog 生命周期持有、`holds_writer_lock()` 原语义），不把 `self.writer_lock` 移进短生命周期租约，因此 turn 结束后 `EventLog` 仍持有 `.writer.lock`，`te sessions delete` 的原有互斥不被削弱。
  - 新增 `pub struct SessionLease` 与 `EventLog::try_acquire_session_lease(current: Option<&Arc<SessionLease>>) -> io::Result<Option<Arc<SessionLease>>>`：锁文件为同目录 `<log文件名>.session.lock`，单次 `try_lock_exclusive` 无 2s 睡眠；同一 EventLog 上已有活租约时只允许持有同一 `Arc` 的调用方复用；EventLog 只存 `Weak`，Runner 持强 `Arc`；内存 EventLog 用无 OS 文件租约做同 EventLog 排他。
  - 新增测试证明**同目录不同文件名**的两个 EventLog 可同时持有各自执行租约（覆盖子 agent 共享 `artifacts` 目录场景）。
- **`EventLog::replay` 顺序**：先 `open_nonblocking_session_lock(path)` 非阻塞抢按文件执行锁，抢不到立即返回 `ErrorKind::WouldBlock`（不在活跃 Runner 执行时读/补换行）；持锁完成读文件与撕裂尾换行修复并 fsync 后释放临时执行锁，再按非阻塞方式 best-effort 拿 `.writer.lock` 保存在返回 EventLog 中。
- **句柄路径身份校验（修 `prop_bug_054` 真实回归）**：缓存句柄在 `emit` 时先查路径是否仍指向同一文件（Unix `dev/ino`；Windows 用稳定 std 的 `creation_time`/`last_write_time`/`file_size` + `is_file`，不使用未稳定的 `windows_by_handle`）；外部重命名/替换日志文件或在原路径建目录时丢弃旧句柄重新按路径打开，打不开时写 `cannot append event {seq} to ...` 的 sticky `write_error`。持文件 OS 锁内写入前再校验一次身份防锁间竞争，绝不继续往已改名的旧 inode 静默写入。
- **`EventLog::read_snapshot` 与只读调用分流**：抽取 `parse_event_bytes` 与 `replay` 共用同一容错解析；`read_snapshot` 返回 `file=None` 的内存快照，不修尾换行、不拿写锁。`crates/tea-cli/src/run.rs` 的 `taint status`（只读）、`branch_session`（fork/rewind 写新文件）、`sessions list/show/export` 共 5 处由 `replay` 切到 `read_snapshot`，避免会话正在执行时只读列表空显示或 `WouldBlock`；`resume`、taint `clear`（追加事件）、orchestrator 续跑与 `tea-session::open_for_append` 继续用 `replay` 并在租约占用时 fail-closed。新增单测验证租约期间 `read_snapshot` 成功且磁盘撕裂尾字节原样不动、`replay` 返回 `WouldBlock`，释放租约后 `replay` 恢复。

#### `crates/tea-core/src/kernel.rs`（租约、耐久与热路径）
- `Runner` 新增 `session_lease: Mutex<Option<Arc<SessionLease>>>`、`turn_active: AtomicBool`；`reserve_session_lease` 配合 `SessionLeaseReservation` Drop 清槽。
- 在 `run_loop` 最开头先占 `turn_active` 再拿 session lease，早于 crash recovery、`team_publish_start`、`bus_publish_start` 和模型/工具副作用；同一 Runner 第二个并发 turn 立即 `RunOutcome::Error("turn already running...")`；另一个 Runner 抢同一 session 立即 `RunOutcome::Error`（`session is busy`），不做模型请求。手动 compaction 入口同样先拿租约。
- **耐久屏障**：非 PTC turn 用 `DeferredSyncGuard` 开启 `defer_sync`，Drop 先 `sync_pending` 再恢复立即 fsync；声明顺序保证它在 lease guard 释放前 drop。`event_storage_error()` 先 `sync_pending` 再读 `write_error`；`TurnGuard::end` 发完 `turn/ended` 后立即调用 `event_storage_error()`（fsync），确保 `team_publish_end`/`bus_publish_end` 在 fsync 之后运行。`storage_failure`、审批等待前、pre_tool hooks 前、混合 taint 工具执行前及 turn-end 检查点均调用同步屏障。PTC 保持立即 fsync。
- **广播与 clone 削减**：新增 `emit_to_sinks` 自由函数，在无 event_hook 且无 Bus 消费者时不 `data.clone()`；`ctx.events` 闭包同样按需 clone；`emit` 公开方法签名不变。
- **taint 与 redaction**：`reduce_taint` 反向查找最近 taint 事件；`messages_have_external_envelope` 直接检查 `Block` 结构（不再把 base64 图片块序列化成 JSON 扫描）；`preview`/`stderr_head` 用 `tea_protocol::redact_secrets_cow`，只有返回 `Cow::Owned` 才替换 String，未命中秘密不复制输出（环境秘密收集仍按原每次扫描语义执行，保证环境变量动态变化测试不变）。

#### `crates/tea-core/src/injection.rs`、`crates/tea-core/src/trace.rs`
- `detect_prompt_injection` 用 `char_indices().peekable()` 和按需 `Option<String>` 替代 `Vec<char>` 与全文 `String`；普通文本无字符数组/全文副本分配，原 adjacency、zero-width/bidi/tag/Unicode/base64 测试全过。
- trace `directory_lock` 静态表改存 `Weak<Mutex<()>>`（`len > 512` 清理）。
- `trace.rs` 测试断言 `ProviderVerifier` 记录请求的 `max_output_tokens` 从 800 同步为 2048。

### 4.2 模型流取消、Verifier、辅助角色用量、Planner/A-B 与 HTTP/SSE

#### `crates/tea-llm/src/openai_compat.rs`、`anthropic.rs`、`sse.rs`、`lib.rs`
- `pool_idle_timeout` 10s→90s。SSE producer 循环 `tokio::select!` 增加 `_ = tx.closed() => return`：下游 `EventStream` drop（含 verifier/planner 超时或调用方丢弃）时 producer 立即退出并 drop `reqwest` 响应流，关闭上游连接，不再继续读到服务端超时。`lib.rs` 新增 OpenAI、Anthropic 各一条真实 socket 关闭行为测试。
- OpenAI 兼容流 `OpenAiStreamState::feed_chunk`：线结构体改为 `Cow<'a, str>` 借用（支持 JSON 转义字符串），文本不再先建 `serde_json::Value` DOM 再复制 String。
- `SseReader` 增加 `pos` 游标：每次 `feed` 末尾最多 `drain` 一次，消除逐事件从头 drain 的 O(n²) 字节搬移；`flush` 处理流结束未以换行终止的尾部 `data:`/`event:` 行。附游标/尾行测试。

#### `Cargo.toml`、`Cargo.lock`、`crates/tea-tools/Cargo.toml`、`crates/tea-trace/Cargo.toml`
- workspace `reqwest` features 加 `"http2"`（`native-tls` 保留）；`tea-tools` 加 `ignore = "0.4"`（lock 中已有 0.4.33）；`tea-trace` 加显式 `memchr = "2"`（包原本已在 lock 中）。
- `Cargo.lock` 由离线 Cargo 更新：实际编译新增 `h2 0.4.21`、`fnv 1.0.7` 及 `hyper`/`reqwest` 的 `h2`/`http2` 边和 `tokio-util` `libc` 边；解析 `http2` 弱依赖语法还在 lock 元数据写入 `hyper-rustls`、`rustls`、`rustls-webpki`、`ring`、`tokio-rustls`、`subtle`、`untrusted`、`getrandom 0.2.17` 等条目，并将部分 `"getrandom"` 引用消歧为 `"getrandom 0.4.4"`。已用 `cargo tree` 核实当前 `native-tls` 构建不激活 `hyper-rustls`/`ring`（编译日志也未编它们），SPDX 均为宽松许可证，`--locked` 构建与 `cargo metadata` 通过。

#### `crates/tea-core/src/usage.rs`（新）、`lib.rs`、`planner.rs`
- 新增并根导出 `pub type UsageCallback = Arc<dyn Fn(&Usage) + Send + Sync>`（`pub mod usage`），规避 `async_trait` 下借用闭包 HRTB/`'static` 问题。
- `Planner` 新增 `plan_with_timeout_metered(..., on_usage: Option<UsageCallback>)`，旧 `plan_with_timeout` 委托到它；`max_output_tokens` 700→2048（思考模型 reasoning 预算不再轻易挤爆 700 导致 JSON 截断）；~~`Usage` 一到手立即回调 `on_usage`~~ → **§12 更正**：该初版会对 Anthropic 拆分 usage 事件逐条上报导致重复计数/input 被 0 覆盖；已改为 `UsageAccumulator` 按 `Usage::merge_max` 合并、每次请求只 flush 一条（见 §12.1/§12.2）。

#### `crates/tea-core/src/verifier.rs`
- `Verifier` trait 保留旧 `verify` 签名不变，新增带默认实现的 `verify_with_cancel(..., cancel: CancellationToken, on_usage: Option<UsageCallback>) -> Result<VerifyVerdict, String>`（默认调用旧 `verify` 并包 `Ok`，外部自定义实现源码兼容）。
- `ProviderVerifier` 私有 `run_verdict`：`max_output_tokens` 800→2048；request 建立与每次 `stream.next()` 与 `cancel.cancelled()` `select`；~~`Usage` 即达即回调~~（§12 更正：改为 `UsageAccumulator` 合并一次）；transport/流错误/取消返回 `Err(String)`（基础设施不可用）；模型返回文本但 JSON 解析失败/缺字段仍返回 `Ok(rejected)`（内容审查 fail-closed）；保留 trace 记录。兼容旧 `verify` 仍返回 `VerifyVerdict`。

#### `crates/tea-core/src/kernel.rs`（辅助计量与 verifier 策略）
- 新增 `emit_role_usage` 与 `role_usage_callback`，辅助 `usage/reported` 带 `"role"` 字段并走 `emit_to_sinks`。planner/verifier/summarizer 调用前写 `aux_model/started`（`role`、timeout/model）并 `event_storage_error()` fsync。
- summarizer 经 `emit_role_usage` 入账；`compact_with_optional_llm` 增加 `cancel: Option<&CancellationToken>`，auto/overflow compaction 传当前 turn cancel（手动传 `None` 保持原语义）。
- **verifier 策略改变**：用户 turn cancel 优先 `finish_cancelled`；`verify_with_cancel` 返回 `Err` 或外层 `timeout` 到期进入 `verifier_unavailable` helper：写 `verifier/unavailable` 和 `error`（`scope=verifier`, `code=verifier_unavailable`），`turn.end(TurnTerminal::Error, {reason:"verifier_unavailable",...})`，一次返回 `RunOutcome::Error`。不再把基础设施超时当内容 rejected 注入 `[verifier]` 让作者模型重做两轮；内容 rejected 保留原最多两轮拦截与 `Blocked`（`verifier_rejected`）逻辑。这是有意的 fail-closed 取舍：审查没跑成不能放行，也不伪装成模型答案差。原超时测试已更新并通过。

#### `crates/tea-core/src/subagent.rs`、`crates/tea-cli/src/ab.rs`、`ab_props.rs`
- token 聚合统一规则：本日志 `usage/reported`（主+辅助角色）+ 直接子 `subagent/ended`（已是该子树的递归汇总）；`requests` **只**对 `usage/reported` 计数，避免把汇总行 `subagent/ended` 重复算作请求。`subagent.rs` 按此累加四个 token 字段和 requests；CLI 状态行、A/B Tea usage 与 `bus_observe` 同步匹配规则。
- `AbOptions::default().plan_first` 改 `false`。`AbArmResult` 加 `#[serde(default)] pub aux_model_calls: u32`（`aux_model/started` 计数）；`ArmSummary` 加 `#[serde(default)] pub avg_aux_model_calls: f64`；Markdown 输出 `aux model calls/turn` 与交叉顺序说明；`ab_props.rs` 及测试字面量同步。
- 保持先构造 baseline provider 再构造 Tea provider（兼容按构造顺序分配脚本的有状态 mock factory），实际执行按 pair 奇偶交叉 `AB, BA`（`global_pair = task_index + (run - 1) * tasks.len()`）。测试更新为默认 planner 关、显式开启仍跑且 `avg_aux_model_calls==1.0`，新增 `ab_run_counterbalances_baseline_and_tea_execution_order` 断言执行序列 `["baseline","tea","tea","baseline"]`。

#### `crates/tea-cli/src/run.rs`、`tui.rs`、`orchestrate.rs`、`crates/tea-native/src/settings.rs`、`docs/HELP.md`
- `plan_first` 产品入口统一从 `unwrap_or(true)` 改为 `unwrap_or(false)`（`run.rs` 3 处、`tui.rs` 1 处、`orchestrate.rs` 1 处），native `plan_first` 默认改 `false`；`RunConfig::new` 原本就是 `false`。显式 `true` 行为不变；`docs/HELP.md` 中英两行同步说明默认关闭与开启方式。
### 4.3 Bus 与 Team 持久投影

#### `crates/tea-bus/src/events.rs`、`bus.rs`
- `events::apply` 收敛为 `pub(crate)`；`Bus` 持有共享 `Arc<Mutex<ProjectionCache>>`（`proj`、`offset`、`next_line_no`、`initialized`、`file_modified`），clone 句柄共享缓存。
- `refresh_cache`：每次 mutation 在 OS bus 锁内执行；文件消失/截短（`len < offset`）或同长度但 mtime 变化时全量 `reload_cache`；`len == offset` 直接复用；追加增长时从 `offset` seek 读尾部，只解析完整换行前缀，写前修复撕裂尾；应用异常清缓存回退全量 replay。
- 提交路径：`append_events` 一次 `write_all` + `sync_data` 后返回 envelopes 和写入字节数，缓存增量推进并 `events::apply`；若内存 apply 失败只重置缓存，**不向调用方返回假 Err**（避免调用方重试造成重复提交）；`pending.is_empty()` 不写盘。
- 新增 `pub fn observe_peer(&self, peer: &str, entries: &[TranscriptEntry], state: Option<&PeerState>) -> Result<(), BusError>`：transcript 与最新 peer state 合并进一个 `mutate` 事务，一次写盘一次 fsync；Runner 观察走该接口，并用 `bus_observes_kind` 跳过无消费者 kind 的 payload 预 clone。
- 原 crash 每字节偏移属性测试、并发线性化测试全过；新增/保留跨句柄/外部追加/撕裂尾缓存回退测试。

#### `crates/tea-team/src/events.rs`、`board.rs`
- 与 Bus 同模式的共享增量 `BoardCache`：锁内按 offset/长度/mtime 校验增量应用，撕裂尾用 `truncate_board_log` 在写前截断，解析异常回退全量 replay；`events::apply` 可见性改 `pub(crate)`；缓存回写异常不谎报写入失败。
- 新增跨句柄/外部追加/撕裂尾测试，原 Team 并发/crash 测试全过。

### 4.4 工具调度、注册表缓存、文件系统工具与 LSP

#### `crates/tea-tools/src/tool.rs`
- `ToolRegistry` 内部改为 `Arc<RwLock<ToolRegistryInner>>`；`RegisteredTool` 存 `tool` 与注册时捕获的 `spec`（不再每次读 `spec()`）。
- `ToolSpecSnapshot` 缓存排序后的 `Arc<Vec<ToolSpec>>` 和 `all_tokens/mcp_tokens/builtin_tokens`：`all_tokens` 为全量估算，`mcp_tokens` **逐 MCP spec 单独估算求和**（保持原 `context/usage` 公式不变），`builtin_tokens = all.saturating_sub(mcp)`。`register_shared`/`unregister` 在写锁内同步更新并使 `snapshot=None`。
- 新增 `spec_bundle()` 与 `is_parallel_safe(name)`（读缓存 `spec.read_only && spec.parallel_safe`，与旧 `is_parallel` 表达式逐字相同）；既有 `specs/get/names/tools/register/unregister` 签名不变。
- 新增 `registry_cache_tests`：计数 `Tool::spec()` 调用次数，验证重复读取缓存命中、注册/注销正确失效。

#### `crates/tea-core/src/dispatch.rs`
- `is_parallel` 改调 `registry.is_parallel_safe`。
- 连续 parallel-safe 组不再 `join_all`（同 task 内串行推进同步阻塞 future）：改用 `tokio::sync::Semaphore`（`available_parallelism` clamp 到 2..=16）+ `tokio::spawn` 跨 worker 并发执行，按原顺序 await JoinHandle 收结果；非 parallel-safe 仍严格串行成写屏障；`JoinError` 转为对应 `call_id` 的 `ToolResult::error`。原 `parallel_reads_overlap`、`writes_run_serially_in_order`、step timeout 测试全过。

#### `crates/tea-tools/src/glob.rs`、`glob_props.rs`
- `walk_builder` 统一 `ignore` 配置：`hidden(false)`、`git_ignore(true)`、`git_global(false)`、`git_exclude(true)`、`parents(true)`、`ignore(true)`、`require_git(false)`、`follow_links(false)`，`filter_entry` 跳过 `WALK_SKIP_DIRS`；无 `.git` 目录也尊重 `.gitignore` 且不跟随 symlink。
- `walk_files(root, max_files)` 公开签名不变：用 `ignore` **单线程顺序迭代 + `sort_by_file_name`**，最多读 `max_files + 1` 个文件即停，输出排序后的前 `max_files` 个；只有存在第 `max_files+1` 个文件才 `truncated=true`（跨调用确定，原 BUG-058 `walk_files` 属性测试不改通过）。
- `GlobTool`：编译一次 `Arc<CompiledGlob>`，谓词在遍历中执行，非匹配 `.txt` 不消耗 `max_walk_files` 匹配配额（另有 500,000 访问文件安全上限）；`walk_filtered` 并行收集命中路径后统一排序再截 `match_cap`，保证跨线程调度下子集确定；`limited = visited_limited || match_limited`。公开 `execute` 用 `spawn_blocking` 调同步 `run_blocking`；`#[cfg(test)] async fn run` 保留测试调用形态。输出保留原 `"walk truncated at ..."` 文案。
- **属性 oracle 调整**：旧 `prop_bug_058_glob_tool...` oracle 先 `walk_files(cap)` 再过滤，把「非匹配挤占 cap」写进了预期。现改为从全部物化 `visible` 求排序去重的 `all_matches`，再 `take(cap)` 并独立计算 `walk_truncated`/`match_truncated`。另新增独立测试：40 个 `.txt` + 1 个 `.rs` 在 cap=5 下找到 `.rs` 且 `!truncated`，且 `.gitignore` 内 `.rs` 不返回。没有放宽断言或加 `#[ignore]`。

#### `crates/tea-tools/src/grep.rs`
- `GrepTool.run` 保留同步私有签名，`execute` 改 `spawn_blocking` 调 `GrepTool.run`（JoinError 转工具错误）。
- 复用确定性 `walk_files`；内容扫描用 `available_parallelism().clamp(1, 8)` 个分块经 `std::thread::scope` 并行调用 `scan_file_bounded`，按 chunk 顺序 join、按原排序文件顺序合并，输出顺序完全确定。
- `scan_file_bounded` 先查文件大小 `<= 4MiB`，用 `std::fs::read` + `std::str::from_utf8` 避免多余 `String` 分配，单文件最多收 `max_matches` 条并记录 `file_capped`（是否有第 `max_matches+1` 个匹配）。合并时严格按 `room` 判断是否真超出，精确 cap 不误报。`scan_lines` 匹配算法本身未改，3000 组随机参考对比属性测试通过。

#### `crates/tea-tools/src/read.rs`
- `execute` 改 `spawn_blocking`。用 64KiB `BufReader::fill_buf` 流式完成：SHA-256 + `size`（与 `FileFingerprint::from_bytes` 完全一致）、跨块 UTF-8 边界增量校验（EOF 有残缺序列则报 InvalidData，与原 `read_to_string` 一样失败）、总行数统计。
- 只保留 `[start, start+limit)` 窗口内每行前 8,192 字节及行原始字节长；2,000 个四字节码点最多 8,000 字节，故足以渲染前 2,000 字符并精确判断是否截断。只在 `\n` 终止时去 `\r`，与 `str::lines()` 一致。保留 50KB 输出上限、`full_read`/INV-B-16 长行不给 full credit、`[unchanged]` 与 ledger range 规则。
- 新增等价测试覆盖 CRLF、EOF 孤立 `\r`、2600 个四字节 emoji 行、跨 64KiB 边界超长行、多组 offset/limit、`[unchanged]` 与非法 UTF-8 错误。

#### `crates/tea-tools/src/lock.rs`、`write.rs`、`edit.rs`、`revert.rs`、`office.rs`、`patch.rs`
- 公开同步 `acquire_workspace_lock(s)` 不变；新增 `acquire_workspace_lock_async` 在 `spawn_blocking` 内调同步获取，避免 20ms 轮询 sleep/condvar 等待占住 Tokio worker。
- `write`、`edit`、`revert`、`office_create`、`office_edit` 改 `.await` 异步锁 helper，锁 guard 仍覆盖读指纹→ledger→写盘全过程；`apply_patch` 的 `plan_and_apply`（多目标排序文件锁、读校验、写/回滚、ledger）整体放 `spawn_blocking`。原持锁互斥测试（`a.txt` 在任一目标锁未齐时不提前写）通过。

#### `crates/tea-lsp/src/client.rs`、`diagnostics.rs`、`src/bin/tea-fake-lsp.rs`
- channel 改为 `(String, Option<i64>, Vec<Diagnostic>)` 解析 `version`；新增 `next_diagnostics_versioned(timeout_ms)`，旧 `next_diagnostics` 包装成 2 元组兼容。
- `collect` 记录目标规范化 URI 的 `expected_versions`（didOpen=1、didChange 递增）和最近批次 version：所有目标均收到 `version == expected` 的批次时以 `quiet.min(200ms)` settle（**空诊断也一样**）；缺 version 或未齐时回退原 `has_nonempty_latest ? quiet : empty_quiet`。`LspTiming::default()` 未改，BUG-122 无 version 冷索引保护原样保留。
- `LspDiagnostics::detect` 加 `LazyLock<Mutex<HashMap<String,(Instant,Option<LspSpec>)>>>` 60s 探测缓存（key 含 canonical root 与 `TEA_LSP_CMD/ARGS/LANG`，表超 128 清理/限容），只缓存进程/PATH 探测结果，每次返回新建 `Arc<LspDiagnostics>`（独立 server session，避免跨 Runner `shutdown` 互杀）。
- `tea-fake-lsp` 增加可选 `--versioned-diagnostics`（默认不传参协议输出不变）。新增 `versioned_clean_batch_does_not_wait_empty_quiet_window`：`empty_quiet_ms=3000` 下立即回版本匹配空批次，断言 <1.5s 且 `note.is_none()`；实际所在测试二进制 4 个测试共 0.44s 通过。

#### `crates/tea-core/src/kernel.rs`（Runner LSP worker）与 `kernel_tests.rs`
- 用纯应用 `apply_step_diagnostics_report` + 非阻塞 `drain_step_diagnostics`（只接受 `gen == scheduled_gen && gen > applied_gen`）替代同步阻塞的 `run_step_diagnostics`，保留原事件、错误计数、`[diagnostics]` 注入和 unavailable 只报一次语义。
- `LspWorkerTask` Drop abort 未完成任务；修改步骤后对累计 `changed_files`（本来就只含 `diag.handles` 路径）调度新 worker，给快速结果 25ms 有界等待窗口（借用 handle），慢任务后台与后续模型请求重叠。loop 顶部模型请求前 drain；`calls.is_empty()` 开头最多再等未完成 worker 2s（超时 abort）后 drain；最终 `lsp_errors>0` gate 的 refresh 保留一次语义但包 2s timeout。
- 原快速 LSP 两次诊断/`reqs[1]` 含 `[diagnostics]`、gate 拦截一次、unavailable 不阻塞测试原样全过；新增 `slow_lsp_does_not_delay_next_model_request`（LSP sleep 1.2s，第 2 次模型 `stream` 距第 1 次 <800ms 且 turn Finished）通过。
### 4.5 搜索、Trace、RPC、Native UI 与性能门禁

#### `crates/tea-search/src/manifest.rs`、`segment.rs`、`index.rs`、`tests/search.rs`
- postings 从 `Vec<Posting{doc,pos,off}>` 改为 `BTreeMap<String, Vec<u32>>` doc id 列表；`build_chunk` 对每词 id 排序并 `dedup`；`postings_docs` 直接 `extend`。短语/邻近评分与 snippet 本就从源 doc 文本计算，posting 只负责候选召回，全量测试验证结果不变。
- `MANIFEST_VERSION` 1→2：版本不符加载为空 manifest，下次 `sync` 自动全量重建；契约测试更新为 v2 并断言不含 `"doc"/"pos"/"off"`、含 `"w:cache":[0,1]`；集成测试版本断言改为同步后的 `expected_version`。
- `SessionSearch` 新增 `verified: Mutex<HashMap<String, SegmentStamp>>`（`source_size/source_mtime_ns/segment_len/segment_mtime_ns/docs`）：segment 完整校验后记录指纹，后续 `sync_one` 在指纹不变时跳过全量读取/解码；重建、追加、删除或校验失败路径清理对应指纹。**注意**该缓存优化重复 `sync`，冷 `search` 读取 segment 的路径未改成 mmap。
- `search` 先算 `candidate_docs`，为空直接 `continue`，不再为无候选 session `flatten_docs`。新增严格递增去重单测；`tea-search` 全量测试通过（见 §8）。

#### `crates/tea-trace/src/lib.rs`、`search.rs`、`store.rs`
- 导出 `TraceSearchQuery`（`new`、`is_empty`、`matches_record`），预 lowercase query：匹配走布尔短路，不构造 `SearchHit`/snippet/field label；ASCII 路径用 `memchr` 稀有字节锚点查找，零中间 String 分配；非 ASCII 与 `İstanbul` 等特殊映射保留原 `.to_lowercase()` 语义。原 `tea_trace::search` 签名与 snippet 行为不变，新增一致性测试。
- `store.rs`：`APPEND_CACHE` 加 60s 空闲清理与 256 项 LRU 上限；新增流式 `scan_trace_meta`（`BufRead::read_until` 逐行反序列化 `TraceRecord` 计算 seq/计数，不保留全文件 `Vec`）供冷 `append_record` 和 `TraceLog::open` 使用，撕裂尾与 seq 单调由原 store 测试覆盖。

#### `crates/tea-rpc/src/server.rs`
- `RpcServer` 新增私有 `search_engine: Option<Arc<tea_search::SessionSearch>>`，构造时 `open` 一次（失败为 None）。`search_sessions_data` 显式接收 engine/config_dir/workspace（保持 RPC config 根目录隔离）；删除每次先显式 `engine.sync` 的重复同步（`SessionSearch::search` 内部对 stale 做增量 sync）；内部 sync 失败自动 `scan_search`，外层 `search_blocking` Err 或 engine 为 None 时也回退 `scan_search`。
- `RpcCommand::SearchSessions` 改为 `tokio::spawn` 内 `spawn_blocking` 执行，命令循环不 await 结果，完成后按原请求 `id` 通过 `out_tx` 回 `RpcOut`（含 JoinError 分支）。Stop、审批和其他请求不被磁盘搜索卡住；响应带原 id，多并发搜索可按完成顺序回帧，`SessionSearch` 内部状态有锁保护。`rpc_search_sessions_returns_hits_superset_within_and_errors` 与全部 RPC 测试通过。

#### `crates/tea-native/src/app.rs`、`src/ui/editor.rs`、`src/perf_bench.rs`
- `NativeApp` 新增私有 `trace_loaded_signature: Option<(String, u64, u64)>`（`summary.path`、源 trace 文件 len、mtime_ms；Tea 路径选择规则与原来一致）。源签名未变直接跳过加载（含空文件）；变化或清空时正确 bump `trace_records_version`（修掉清空不 bump 导致 filter/detail cache 不失效的边角）并清/重设 signature。`filtered_trace_records` 用一次预处理的 `TraceSearchQuery` 配合 `role_matches && (query.is_empty() || matcher.matches_record(record))` 短路过滤。
- `editor.rs`：全局单槽 cache 改为固定 Id 下 `EditorCachePool`（16 项有界 LRU `(path, Arc<Mutex<EditorRenderCache>>)`，访问后移末尾、超 16 淘汰最旧），避免分栏/切 tab 互相驱逐，也避免按路径存 egui temp 导致打开文件越多永久驻留越多。`editor_stats_cached` 增加 `path` 参数（两处调用同步）。新增测试验证同路径同 Arc、异路径不同 Arc、超 16 项淘汰最旧。
- `perf_bench.rs` 仅加注释说明 `trace_search` 事先预热了 filter cache，测的是缓存帧绘制而非冷搜索（未改测量代码、未运行 benchmark）。

#### `docs/perf/budgets.json`、`docs/perf/README.md`、`.github/workflows/perf.yml`
- 旧公式 `max(4.0, median*5)` / `max(6.0, p90*6)` 对 0.2ms 场景允许约 20–28 倍退化；改为 `max(0.75, median*3)` 与 `max(1.0, p90*2.5)` 并按 README 步长向上取整。例如 `control_empty_chat` `4/6`→`0.75/1.0`、`tool_card_code_json_8kb`→`0.75/1.0`、`editor_200kb_typing` `200/300`→`100/120`、`trace_search`（预热缓存绘制）→`2.0/16.0`。
- 写记录时发现并修正两处取整不一致（`control_empty_chat`、`diff_tab` median 对齐为公式下限 `0.75`）；JSON 与 README 表格一致，label 集合和 `schema:1` 不变。
- README 明确 `trace_search` 是预热 filter cache 帧绘制，冷搜索由行为测试保障而非虚构冷搜索 SLA。`perf.yml` 加 `pull_request: branches: [main]`（原 schedule/dispatch 保留）。**本轮未运行 `perf-check` 验证紧预算在 CI 机器上的通过率**（§9 第 11 项）。

## 5. 公开 API、配置、事件、Schema 与依赖变更汇总

| 类别 | 变更 | 兼容性/迁移说明 |
|---|---|---|
| Rust 公开类型/方法 | `EventLog` 新增 `set_deferred_sync`、`sync_pending`、`try_acquire_session_lease`、`read_snapshot`；新增 `SessionLease` | 纯新增；`emit` 默认仍同步 fsync。 |
| 行为兼容变化 | `EventLog::replay` 在 `<log>.session.lock` 被活跃 Runner 或另一 replay 持有时立即返回 `io::ErrorKind::WouldBlock`；新增纯只读 `read_snapshot`（不修复/不写文件、不拿写锁、返回 `file=None` 的内存快照）供只读/派生新文件场景使用 | 以前 replay 在写者活跃时无锁读/补换行；现在 fail-closed。并发打开同一会话的调用方需处理 `WouldBlock` 或稍后重试。 |
| `Verifier` trait | 新增默认方法 `verify_with_cancel(..., cancel, Option<UsageCallback>) -> Result<VerifyVerdict, String>` | 保留旧 `verify`，外部实现者源码兼容；未覆盖默认方法的实现内部流不响应 cancel，但 Runner 外层 timeout/turn cancel 仍兜底。 |
| `UsageCallback` | 新增 `tea_core::usage::UsageCallback` 并从根重导出 | 纯新增。 |
| `Planner` | 新增 `plan_with_timeout_metered`；`plan_with_timeout` 委托过去；planner/verifier 输出预算 700/800→2048 | 旧 `plan_with_timeout` 签名不变；trace 记录 `max_output_tokens` 变为 2048（测试已同步）。 |
| `ToolRegistry` | 新增 `spec_bundle()`、`is_parallel_safe()`；`specs/get/names/tools/register/unregister` 签名不变 | `Tool` trait 未改；`spec` 注册时捕获一次，动态改 `spec()` 的自定义工具需重新注册刷新快照。 |
| LSP 客户端 | 新增 `LspClient::next_diagnostics_versioned`；旧 `next_diagnostics` 保留 2 元组 | 原接口源码兼容。 |
| Trace 搜索 | 导出 `tea_trace::TraceSearchQuery` | `tea_trace::search` 原签名不变。 |
| A/B JSON | `AbArmResult` 增 `aux_model_calls`，`ArmSummary` 增 `avg_aux_model_calls` | 均有 `#[serde(default)]`，旧结果可读；新 JSON 多两个字段。 |
| 配置默认值 | `plan_first` 在 CLI/TUI/orchestrate、native settings、A/B 默认关闭 | 显式配置/参数/UI 传 `true` 不变；不传配置时少一次 planner 前置模型调用。 |
| 新增/变化事件 | 新增 `aux_model/started`、`verifier/unavailable`；辅助 `usage/reported` 带 `"role"`；verifier infra 失败 `turn/ended` 带 `reason:"verifier_unavailable"` | 主模型 `usage/reported` 结构不变；外部 token 汇总需按 `usage/reported` + 直接 `subagent/ended` 规则避免重复。 |
| 搜索索引格式 | manifest v1→v2，posting 为 `u32` 数组 | 旧 manifest 视为空并在下次 sync 自动重建；期间可回退源日志扫描。 |
| 依赖与特性 | `ignore`、`memchr` 显式依赖；reqwest `http2` | 离线 `--locked` 通过；当前 `native-tls` 编译只激活 `h2` 链，lock 里 `hyper-rustls`/`ring` 未激活。 |
| 性能门禁 CI | `perf.yml` PR 触发；预算收紧 | 本机本轮未跑 `perf-check`；建议合并后在标准 CI runner 验证一次。 |

## 6. 为什么“100 倍”不能在这一轮直接宣称已达成

1. 用户明确要求本轮不做性能对比实验，因此没有任何「实测加速 N 倍」数字；脱离 workload、基线 commit、机器负载、冷/热缓存和模型 token 延迟口径谈 100x 都不严谨。
2. 100x 级收益只能来自**算法阶/固定等待消除**：例如 Bus/Team 全量 replay 的 O(N²) 累计读写改增量后常态追加近似 O(1) 新字节；LSP 每次 clean 固定 4s 或同步阻塞整个模型轮次改为后台重叠；SSE 游标把 O(n²) 内存搬移降为线性；RPC 搜索不再卡住 Stop/审批。这类内部热点在特定规模下可获得数量级提升。
3. 端到端任务耗时若由模型首 token、模型生成 token/s 或外部子进程决定，客户端优化无法把端到端时间压到 1/100。且本轮为最小风险保留了 owned `Vec<ToolSpec>` 请求拷贝、JSON segment 帧、非虚拟化整文高亮 galley 等非极限形态（见 §9）。

## 7. 测试与记录纪律说明

- 所有测试设置独立 `TEA_CONFIG_DIR`，命令带 `--offline --locked`（仅一次为更新 `tea-tools` 的 `ignore` lock 本地条目运行不带 `--locked` 的 `cargo check`，随后恢复 `--locked`）。
- 中间失败（并行 walker 非确定子集与旧 oracle 冲突、目录锁误作租约导致嵌套子 agent 失败、`with_file` 提前打开破坏惰性故障注入测试、单包测试漏建 `tea-fake-dap`、纯 bin crate 误传 `--lib`、Windows 命令行超长写文档失败）全部保留在 `.tea` 进度日志和下方命令历史，不以后来的绿掩盖。
- 没有放宽断言、删除测试或给失败测试加 `#[ignore]`。契约变化只同步 oracle/字面量并补更强独立测试。

## 8. 验证命令与真实结果

以下命令均在 `E:\My agent\tea`、PowerShell 中运行，统一前置：
`$env:PATH='C:\rust-dlltool;C:\rust-gnu\bin;'+$env:PATH` 和独立临时 `$env:TEA_CONFIG_DIR`。

### 8.1 最终编译、格式与 Clippy 结果（全部为最后一次真实执行）

| 命令 | 结果 |
|---|---|
| `cargo clippy --offline --locked --all-targets --no-deps --keep-going -p tea-protocol -p tea-bus -p tea-team -p tea-trace -p tea-search -p tea-llm -p tea-tools -p tea-core -p tea-lsp -p tea-rpc -p tea-cli -p tea-native -- -D warnings` | **exit 0，0 warnings**（`Finished dev profile` 13.20s）。覆盖这 12 个受影响 crate 的 lib/bin/test 目标；外部 3 个未提交 `ui/*.rs` 文件也随之通过 lint，未被编辑。 |
| `cargo check --offline --locked --all-targets`（同上述 12 个 `-p` 包） | **exit 0**（覆盖所有 tests/benches 的编译，未运行 bench）。 |
| `rustfmt --edition 2021 --config-path rustfmt.toml --config skip_children=true --check`（§11.2 精确 51 个 `.rs` 文件） | **exit 0**；外部 3 个 `.rs` 格式化前后 SHA-256 完全一致。 |
| `cargo metadata --offline --locked --no-deps` | **exit 0**。 |
| `cargo tree --offline --locked -p tea-llm` 与 `cargo tree --offline --locked --target all -p tea-llm -i hyper-rustls` / `-i ring` | 正向树含活跃 `h2 v0.4.21`、`hyper-tls` 和 HEAD 原本已有的 `rustls-pki-types`，不含 `rustls` crate/`ring`；两个反向 `-i` 均打印 `nothing to print` 且 exit 0，确认 rustls TLS 后端/ring 未激活进编译树。 |
| `docs/perf/budgets.json` 与 HEAD 对比脚本 | JSON 合法、`schema=1`、15 个 label 集合与 HEAD 完全相同，且每个 `max_median_ms <= max_p90_ms`；表格 median 值与公式对齐。 |

### 8.2 测试执行汇总（非重叠测试目标合计 **1560 通过 / 0 失败 / 17 忽略**）

下表只统计互不重叠的测试目标；同一 lib 在多条命令中被重复跑过时只计一次。所有数字均为相关代码在最终形态（或随后只改无关 clippy 表达式且已由 §8.1 全量编译/Clippy 覆盖）的真实输出。

| Crate / 范围 | 执行命令与覆盖目标 | 最终通过 / 失败 / 忽略 |
|---|---|---|
| `tea-protocol` | `cargo test --offline --locked -p tea-protocol --lib --tests --no-fail-fast`：lib 41 + `invariants_protocol` 10（含 INV-R-08 并发写 seq 唯一、任意字节前缀 replay）+ `properties_event` 4（含 BUG-054 sticky write error）+ `properties_redact` 8 | **63 / 0 / 0** |
| `tea-tools` | 最终 lib 套件 227 通过/3 忽略；全 `--tests` 运行中 7 个集成文件经产物 `--list` 核实：`invariants_tools` 12、`lowbox` 1、`properties_edit_patch` 4、`properties_limits_verify` 3、`properties_process` 3、`properties_sandbox_lock` 10、`properties_web_url` 6（合计 39）；`tea-sandbox-helper` bin 为 0 测试 | **266 / 0 / 3**（lib 227 + 集成 39） |
| `tea-core` | 最终 lib 套件 240 通过/1 忽略；全 `--tests` 运行中 4 个集成文件：`properties_kernel_flow` 4、`properties_kernel_policy` 4、`properties_kernel_state` 4、`properties_planner_injection` 7（合计 19） | **259 / 0 / 1**（lib 240 + 集成 19） |
| `tea-dap` | 统一 `--lib --bins` 中的 lib 测试（`tea-fake-dap` bin 0 测试）；另先执行 `cargo build --offline --locked -p tea-dap --bin tea-fake-dap` 确保工具测试找到二进制 | **3 / 0 / 0** |
| `tea-lsp` | `cargo test --offline --locked -p tea-lsp -p tea-trace -p tea-rpc --lib --tests --no-fail-fast`：lib 13 + `kernel_with_fake_lsp` 1 + `lsp_diagnostics` 4（含 `versioned_clean_batch_does_not_wait_empty_quiet_window`）+ `properties_lsp` 10 + `real_servers` 3 | **31 / 0 / 0**（注：`real_servers` 按测试自身设计在无可用 server 或初始化失败时打印 skip 后返回 `ok`，未把 3 个 `ok` 都当成真实外部 server 已验证） |
| `tea-rpc` | 同一 `--lib --tests`：lib 70（含 `rpc_search_sessions_returns_hits_superset_within_and_errors`）+ `properties_protocol` 7 | **77 / 0 / 0** |
| `tea-trace` | 同一 `--lib --tests`：lib 37 + `store_integration` 2 | **39 / 0 / 0** |
| `tea-search` | `cargo test --offline --locked -p tea-protocol -p tea-bus -p tea-team -p tea-search -p tea-llm --lib --tests --no-fail-fast` 中的 tea-search：lib 53 + `tests/search.rs` 23 | **76 / 0 / 0** |
| `tea-bus` | 同一命令：lib 30 + `tests/bus.rs` 19 + `invariants_bus` 2（含每字节偏移 crash 恢复、并发线性化） | **51 / 0 / 0** |
| `tea-team` | 同一命令：lib 16 + `tests/board.rs` 18 + `invariants_team` 2 | **36 / 0 / 0** |
| `tea-llm` | 同一命令 lib 60（含两个 receiver-drop 上游 socket 关闭测试）+ 单独执行 `--test invariants_llm --test properties_requests --test properties_stream`（9 + 15 + 17 = 41）；LLM 代码此后未再改 | **101 / 0 / 0** |
| `tea-workspace` | `cargo test --offline --locked -p tea-workspace -p tea-session --lib --no-fail-fast`（含 `delete_session_ex_waits_for_writer_lock_busy_then_succeeds`） | **105 / 0 / 0** |
| `tea-session` | 同一命令（含 `open_for_append`、撕裂 UTF-8 尾与 generation 测试） | **20 / 0 / 0** |
| `tea-cli` | `cargo test --offline --locked -p tea-cli --bin te --test sessions_cli --test properties_cli --no-fail-fast`：`te` bin 104 + `properties_cli` 3（含 BUG-072）+ `sessions_cli` 7；最终另跑 `--test taint_cli` 2/2 | **116 / 0 / 0**（其余 CLI 集成文件只编译/lint 未全部执行，见 §8.4） |
| `tea-native` | 最终 `cargo test --offline --locked -p tea-native --bin tea-native --no-fail-fast --quiet`（在最新 `EventLog`/`run.rs`/clippy 改动后重新链接） | **317 / 0 / 13**（13 个忽略含 perf bench，不运行） |
| **非重叠合计** | 上述 15 组相加（脚本计算核对：`sum(groups.values()) == 1560`） | **1560 / 0 / 17** |

`tea-search` 的 1 个 doctest 在更早切片验证中通过（53 unit + 23 integration + 1 doctest）；最后的 `--lib --tests` 不含 doctest，因此上方非重叠合计未计入该 doctest。

### 8.3 中间失败与修复经过（严格保留，不用后续成功掩盖）

| 次序 | 尝试的命令/阶段 | 真实失败现象 | 根因与修复 | 最终状态 |
|---|---|---|---|---|
| 1 | 初次 `cargo check --offline -p tea-tools --all-targets`（为 `ignore` 更新 lock） | exit 101：`glob.rs` `Arc<CompiledGlob>` 被闭包 move 后仍借用（E0382），`spawn_blocking` 里调了 `async fn run` 返回 Future（E0308） | 拆同步 `run_blocking` 给 blocking 执行，谓词闭包用单独 clone 的 `Arc` | 后续 check 通过 |
| 2 | `cargo check --offline --locked -p tea-tools -p tea-core --all-targets` 第一轮 | `glob` 测试/props 5 处对改同步后的 `run` 仍 `.await`（E0277）；`read` 缓冲 `reader.consume(buf.len())` 借用冲突（E0499） | `#[cfg(test)] async fn run` 兼容包装 + `run_blocking`；`consumed_len` 在作用域内取出再 `consume` | `tea-tools + tea-core` all-targets check exit 0 |
| 3 | 首次 `cargo test -p tea-tools --lib` | 228 个测试中 **222 通过 / 3 失败 / 3 忽略**：debug fake adapter 缺 `tea-fake-dap`；Glob/Grep 两个 `prop_bug_058` 因并行 walker 按匹配提前退出导致两次 `walk_files` 子集不同、非匹配挤占 cap | 先构建 `tea-fake-dap`；`walk_files` 改单线程排序 `ignore` 遍历确定子集，Glob 改谓词遍历收集后排序截 cap；更新 Glob 新契约独立 oracle 并加非匹配/`.gitignore` 专项测试 | lib **227/0/3**，7 个 tools 集成目标也全过 |
| 4 | 补新测试后立即重跑 tools | 新增 read 测试 2 处编译错误：`ToolStatus::is_ok()` 不存在、`&Arc<PathBuf>` 不能直接给 `remove_dir_all`；另有未用 `dir_canon` warning | 改 `r.status == ToolStatus::Ok`、`ctx.cwd.as_path()`，删未用变量 | 后续 227/0/3 通过 |
| 5 | 首轮多 crate lib 测试中的 `tea-core` | 241 个测试中 **237 通过 / 3 失败 / 1 忽略**：`event_log_write_failure`（目录目标使 `with_file` 提前 Err）、verifier trace `max_tokens` 左 2048 右 800、子 agent 深度测试孙 agent 报 session busy 耗时 2.03s | 恢复 `with_file`/`set_file` 惰性打开；`max_output_tokens=2048` 是思考模型预算有意调整故同步断言；发现原 `.writer.lock` 是目录级且被租约 take 走后丢失，改为独立按文件 `<log>.session.lock` 非阻塞租约 | 最终 `tea-core` lib **240/0/1**，嵌套子 agent 测试通过 |
| 6 | `tea-protocol` 首次全套集成中的 `properties_event` | `prop_bug_054_append_failure_is_sticky_from_any_index` 失败（`j=1,k=1`，`write error must be recorded`） | 外部 `rename` 日志文件后原路径建目录，缓存句柄仍写旧 inode；加入每次 `emit` 与 OS 锁内路径身份校验、变更时重开当前路径、统一 `cannot append event {seq}` 错误文本 | 协议全套 **63/0/0** |
| 7 | 身份校验第一版编译 | Windows `volume_serial_number`/`file_index` 触发 E0658（`windows_by_handle` 未稳定）；测试 `expect_err` 要求 `EventLog: Debug`（E0277） | 改稳定 std `creation_time/last_write_time/file_size` 元组；测试改 `.err().expect(...)` | 编译及协议测试通过 |
| 8 | `EventLog::replay` 收紧后的只读调用审查 | 静态审查发现 `sessions list/show/export/taint status` 也用 `replay`：若会话有活跃租约，`replay` 的 `WouldBlock` 会让只读命令失败或把活跃会话显示为空 | 新增不写盘不抢锁的 `EventLog::read_snapshot` 内存快照并切换 5 处只读/派生新文件调用；真正追加/resume 仍用 fail-closed `replay` | 新增专项测试及 CLI `sessions`/`taint_cli` 测试通过 |
| 9 | Clippy round 1 | `tea-protocol` lib test 2 个 `-D warnings`：`assert_eq!(..., true)`、`create(true)` 未写 `.truncate(...)`；其余包未继续 | `assert!`、补 `.truncate(false)`；下一轮起加 `--keep-going` | 见第 11 项最终全过 |
| 10 | Clippy round 2 / round 3 | round 2 卡在 `tea-tools`（多余 `display_root` shadow、多余 `as usize`）；round 3 只剩 `tea-cli` 测试 `idx % 2 == 0` 触发 `manual_is_multiple_of`（日志确认其余 11 crate 全目标零告警） | 删多余 shadow/cast；改 `idx.is_multiple_of(2)` | round 4 Clippy `-D warnings` **exit 0，0 warnings** |
| 11 | 纯 bin crate 测试命令形态 | `tea-cli`、`tea-native` 传 `--lib` 报 `error: no library targets found` | 改用 `--bin te` / `--bin tea-native` | 测试正常执行并全部通过 |
| 12 | 文档初次单次写入 | PowerShell CreateProcess 报 `os error 206`（命令行长度超限），进程未启动文件未写 | 分段顺序 AppendAllText 写入 | 记录完整写入 |

### 8.4 明确未运行或只编译未执行的检查

1. **性能实验全部未跑（用户明确要求）**：未运行 `cargo xtask perf-check`、`cargo bench`、任何 release benchmark、`perf_bench`（测试中保持 ignored）或修复前后性能对比脚本。因此收紧后的 `budgets.json` 只做了公式/JSON/label 一致性核对，未在本机 release 测量验证。
2. **真实模型 A/B 与付费 API 测试未跑**：A/B、planner、verifier 测试全部使用 `MockProvider`/本地假服务器。`tea-tools` 套件中原仓库自带的公网 `web_fetch` 单元测试随 lib 全量运行并通过；未额外调真实 LLM API。
3. **没有跑 `cargo test --workspace --all-targets` 的全工作区执行**：12 个受影响 crate 的 `--all-targets` 已全部 `cargo check` + Clippy 编译通过；其中 `tea-core`、`tea-tools`、`tea-protocol`、`tea-bus`、`tea-team`、`tea-trace`、`tea-search`、`tea-lsp` 的全部 test target 均已执行，`tea-llm` lib+3 集成文件、`tea-native` 完整 bin 已执行。未执行的部分包括：`tea-cli/tests/` 下其余未选中的集成文件（`audit_cli`、`mcp_commands`、`orchestrator_cli`、`plugin_wiring`、`team_cli`、`tui_smoke` 等，已编译/lint）、未修改 crate（如 `tea-orchestrator`、`tea-xtask` 等）的测试。
4. **没有跑全 workspace `cargo clippy --workspace` 或 `cargo fmt --all`**：为避免外部并行脏文件和无关工作被卷入，只对本任务 12 个受影响 crate 做 `--all-targets` Clippy（含外部未提交 native 文件）并只格式化本任务 51 个 `.rs` 文件。`tea-xtask` 本轮无本任务代码改动，未纳入本轮 Clippy `-p` 列表。
5. **未跑 `xtask docs-check` / `xtask license-check` / release-verify**：SPDX 与依赖树用 `cargo metadata`/`cargo tree`/lock diff 人工核对过；`tea-xtask` 属于外部会话刚提交修改的模块，未在本机额外构建运行它的门禁。

## 9. 本轮仅缓解或未实现的架构项（明确未宣称已修）

1. **磁盘倒排仍是 JSON 帧 segment，不是按词 seek 的二进制/mmap 紧凑倒排**：posting 改为排序去重 `u32` 列表，`SegmentStamp` 避免未变化重复 `sync` 解码，但冷 `search` 命中 session 仍读取/解码对应 segment 帧；没有 mmap 页缓存管理的按词项偏移直接 seek 结构。若目标是超大历史会话库冷搜索再提 10–100x，需要独立设计 v3 二进制倒排格式与迁移。
2. ~~**单字符 session 查询仍走全量 `scan_search`**~~ **→ 已在 §12 完成（Phase 9）**：全部选中源已索引且新鲜时走 `w:<c>` + 含该字符 `b:` bigram 候选（不触发 sync），未同步/过期仍回退 `scan_search`。
3. **Trace UI 首次加载/文件变化仍在主线程同步 `load_trace_records` 全量读文件**：本轮跳过未变化 `(path,len,mtime_ms)` 快照（含空文件）并加速冷过滤 matcher；后台分页 cursor 加载与窗口虚拟化数据层未实现。`perf_bench` 的 `trace_search` 仍是预热 filter cache 帧绘制，未新增独立冷搜索 benchmark 场景。
4. **编辑器正文仍不是按行增量虚拟化/单 galley 差分更新**：只做了 16 项 LRU 按文件 cache 隔离，解决分栏/切 tab 互相驱逐和缓存无限驻留；正文编辑后的全量 `syntax::highlight` + galley 重建开销仍在（idle 缓存命中帧不受影响）。
5. **LSP 能力与协作粒度边界**：
   - 仍只做 diagnostics，未实现 `references`/`rename`/`codeAction` 语义工具。
   - Runner 每个新修改步骤 abort 上一代 worker 并对累计 `changed_files` 重新诊断（最新代际优先），没有额外加几百毫秒连续编辑 debounce 定时器，连续编辑下仍可能重复触发快速诊断。
   - `LspDiagnostics::detect` 60s 缓存意味着运行中刚安装的语言服务器最多 60s 后才重新探测；不带 `version` 的服务器 clean 仍走保守 `empty_quiet_ms`（默认 4s）。
6. ~~**统一 `MeteredProvider` trait 装饰器未实现**~~ **→ 已在 §12 完成（Phase 7）**：新增 `tea_core::MeteredProvider`（`UsageAccumulator` 按请求合并、流结束或 drop 时只回调一次、`capabilities` 透传）；绕过 Runner 的外部宿主可选包装它。
7. **`Cargo.toml` release profile 未改**：未加 `[profile.dist]`、未调整 `codegen-units`/`lto` profile（打包/xtask 正被外部会话修改，刻意避开）。
8. **自定义 Tool 动态 `spec()` 快照前提**：注册时捕获一次 `ToolSpec`（注册 key 本来就取 `spec().name`）；若自定义工具无通知地动态改 `spec()` 内容，必须重新 `register_shared` 才刷新缓存。
9. ~~**写工具锁已移出 worker，但锁内后续读写仍在 async task**~~ **→ 已在 §12 完成（Phase 9）**：`write/edit/revert/office_create/office_edit` 的完整临界区（锁 + 读 + 账本 + 写）整体 `spawn_blocking`，并删除 `acquire_workspace_lock_async`。
10. ~~**`sessions delete` 多句柄极端边角**~~ **→ 已在 §12 完成（Phase 8）**：`sessions delete` 在同一 deadline 内取得 `.writer.lock` 与目录下全部 `*.session.lock` 并持有至目录删除；`.deleting.json` 阻止新租约/新 replay。
11. **性能预算未本机跑 release 验证**：公式/JSON 静态一致，但 0.75ms/1ms 等紧预算在不同 Windows runner 上的抗抖动性未经本轮实测（遵守不做性能实验要求）。若 CI 拥挤 runner 有环境噪声，应先采样分布确认口径，不建议直接退回 4ms/6ms 大 floor。
12. ~~**另记录一个外部已知点而非本任务新缺陷**~~ **→ 已在 §12 完成（Phase 8）**：子代理日志改用 `EventLog::with_file_in_shared_dir`（不抢目录级 `.writer.lock`），主会话 `with_file` 语义不变。

## 10. 未触碰的外部文件与需要维护者后续同步的文档

- 外部并行会话的 `crates/tea-native/src/ui/mod.rs`、`ui/overlays.rs`、`ui_tests/settings.rs` 未由本任务修改；若全量检查在这些文件中报错，会按外部基线归因，不修改其代码。
- `README.md` 与 `RELEASE.md` 已被外部会话提交进 `9a5ff8a`，本任务未编辑。维护者合并后建议补同步以下说明（部分已写进 `docs/HELP.md`、`docs/perf/README.md`）：
  1. `plan_first` 产品默认关闭（开启方式见 `docs/HELP.md`），A/B 默认不跑 planner，显式开启仍支持；辅助调用单独暴露 `aux_model_calls`。
  2. Verifier 基础设施超时/传输错误现在发 `verifier/unavailable` 并以 `reason=verifier_unavailable` 一次结束为 `Error`（用户 Stop 仍 cancelled），内容拒绝仍最多两轮并 `Blocked`；自定义 `Verifier` 可覆盖 `verify_with_cancel`。
  3. `EventLog::replay` 遇到活跃会话执行租约非阻塞返回 `WouldBlock`；同目录不同子 agent 日志文件用各自 `<log>.session.lock`，互不阻塞；`sessions delete` 仍兼容目录 `.writer.lock`。
  4. `usage/reported` 现在也包含 planner/verifier/summarizer（带 `role`），外部看板汇总 token 按 `usage/reported` + 直接 `subagent/ended` 规则避免重复计数。
  5. HTTP keepalive 90s、reqwest `http2`、显式 `ignore`/`memchr` 依赖与 `Cargo.lock` 变化，收紧后的性能预算与 PR `perf-check` 触发。
  6. `tea-search` manifest v2 升级后首次 sync 自动重建本地索引。
## 11. 本任务完整文件清单（60 个：58 个已跟踪修改 + 2 个新增未跟踪文件）

以下清单与 `git diff --name-only`（61 个已跟踪改动）和 `git ls-files --others --exclude-standard`（2 个未跟踪文件）交叉核对：61 + 2 − 外部 3 个脏文件 = **60 个**本任务文件。

### 11.1 非 Rust 源文件（8 个）+ 本记录（1 个）
- `.github/workflows/perf.yml`
- `Cargo.toml`
- `Cargo.lock`
- `crates/tea-tools/Cargo.toml`
- `crates/tea-trace/Cargo.toml`
- `docs/HELP.md`
- `docs/perf/budgets.json`
- `docs/perf/README.md`
- `docs/audits/2026-12-31-performance-and-correctness-remediation.md`（本文件，新增）

### 11.2 Rust 文件（51 个，含新增的 `crates/tea-core/src/usage.rs`）
- `tea-bus`（2）：`crates/tea-bus/src/bus.rs`、`crates/tea-bus/src/events.rs`
- `tea-cli`（5）：`crates/tea-cli/src/ab.rs`、`crates/tea-cli/src/ab_props.rs`、`crates/tea-cli/src/orchestrate.rs`、`crates/tea-cli/src/run.rs`、`crates/tea-cli/src/tui.rs`
- `tea-core`（10）：`crates/tea-core/src/dispatch.rs`、`crates/tea-core/src/injection.rs`、`crates/tea-core/src/kernel.rs`、`crates/tea-core/src/kernel_tests.rs`、`crates/tea-core/src/lib.rs`、`crates/tea-core/src/planner.rs`、`crates/tea-core/src/subagent.rs`、`crates/tea-core/src/trace.rs`、`crates/tea-core/src/usage.rs`（新增）、`crates/tea-core/src/verifier.rs`
- `tea-llm`（4）：`crates/tea-llm/src/anthropic.rs`、`crates/tea-llm/src/lib.rs`、`crates/tea-llm/src/openai_compat.rs`、`crates/tea-llm/src/sse.rs`
- `tea-lsp`（4）：`crates/tea-lsp/src/bin/tea-fake-lsp.rs`、`crates/tea-lsp/src/client.rs`、`crates/tea-lsp/src/diagnostics.rs`、`crates/tea-lsp/tests/lsp_diagnostics.rs`
- `tea-native`（4，均为本任务文件）：`crates/tea-native/src/app.rs`、`crates/tea-native/src/perf_bench.rs`、`crates/tea-native/src/settings.rs`、`crates/tea-native/src/ui/editor.rs`
- `tea-protocol`（1）：`crates/tea-protocol/src/event.rs`
- `tea-rpc`（1）：`crates/tea-rpc/src/server.rs`
- `tea-search`（4）：`crates/tea-search/src/index.rs`、`crates/tea-search/src/manifest.rs`、`crates/tea-search/src/segment.rs`、`crates/tea-search/tests/search.rs`
- `tea-team`（2）：`crates/tea-team/src/board.rs`、`crates/tea-team/src/events.rs`
- `tea-tools`（11）：`crates/tea-tools/src/edit.rs`、`crates/tea-tools/src/glob.rs`、`crates/tea-tools/src/glob_props.rs`、`crates/tea-tools/src/grep.rs`、`crates/tea-tools/src/lock.rs`、`crates/tea-tools/src/office.rs`、`crates/tea-tools/src/patch.rs`、`crates/tea-tools/src/read.rs`、`crates/tea-tools/src/revert.rs`、`crates/tea-tools/src/tool.rs`、`crates/tea-tools/src/write.rs`
- `tea-trace`（3）：`crates/tea-trace/src/lib.rs`、`crates/tea-trace/src/search.rs`、`crates/tea-trace/src/store.rs`

### 11.3 明确未触碰的外部文件
- 外部会话未提交脏改动（3 个）：`crates/tea-native/src/ui/mod.rs`、`crates/tea-native/src/ui/overlays.rs`、`crates/tea-native/src/ui_tests/settings.rs`（格式化前后 SHA-256 复核未变，本任务 Clippy/check 只编译了它们）。
- 外部会话已提交进 `9a5ff8a` 的文件：`README.md`、`RELEASE.md`、`tea-xtask` 安装器相关改动与资产——本任务未编辑。

## 12. 续作（Phase 7–10，2026-12-31 晚）：辅助用量合并 / 删除租约协议 / 写工具阻塞 / 单字符索引搜索 / 文档与全量门禁

> 背景：§1–§8 完成后用户要求「继续未完成的任务」，计划文件列出 Phase 7–10。Phase 7–8 的代码在上一轮会话末尾已写入（`usage.rs`、`event.rs`/`sessions.rs`/`subagent.rs`）；本轮补齐了编译与测试验证，并完成 Phase 9–10。

### 12.1 代码改动

- **Phase 7 辅助用量合并（`cache` / `MeteredProvider`）**：
  - `tea-core/src/usage.rs`：`UsageAccumulator`（`Usage::merge_max` 合并、`seen`/`emitted`、`Drop` 时 flush —— 取消 / 超时 / 解析失败也交付一次已观察到的部分用量）；`MeteredProvider`（`Provider` 装饰器：`stream` 包 `MeteredEventStream`、`capabilities` 透传）；`lib.rs` 根导出 `MeteredProvider`。
  - `planner.rs` / `verifier.rs` / `kernel.rs`（summarizer）：循环里 `meter.observe(&u)`，结束后 `meter.merged()` 供 `TraceResponse.usage`（不再出现 input=0 覆盖）；每次请求只写**一条**带 `role` 的 `usage/reported`。
  - 测试：`usage::tests` 2 项（完成 / 中途 drop）、`planner_split_usage_merges_to_one_report_and_timeout_keeps_partial`、`verifier_split_usage_emits_one_report_and_drop_timeout_flushes_partial`、kernel `summarizer_split_usage_writes_one_merged_row_with_summarizer_role` 等（tea-core lib 240→245）。
- **Phase 8 删除与执行租约协议**：
  - `tea-protocol/src/event.rs`：`session_dir_deleting()`（`.deleting.json`）；`replay` 与 `try_acquire_session_lease` 在抢锁前后各查一次，存在即拒绝（`WouldBlock` / `Ok(None)`）；`EventLog::with_file_in_shared_dir`（不抢目录级 `.writer.lock`）。
  - `tea-core/src/subagent.rs`：子代理日志在 `spawn_blocking` 中用 `with_file_in_shared_dir` 打开，去掉每个子代理 2s 的目录锁等待。
  - `tea-workspace/src/sessions.rs`：`acquire_session_locks` 在单一 deadline 内取得 `.writer.lock` 与目录下全部 `*.session.lock`（`try_acquire_session_exec_locks`），持有至 `remove_dir_all` 完成；`.deleting.json` 先行写入阻止新租约。
  - 测试：`deleting_marker_blocks_new_session_lease_and_replay_until_removed`、`shared_dir_log_open_skips_directory_lock_without_waiting`、`delete_session_ex_waits_for_session_execution_lease_without_writer_lock`（tea-workspace lib 105→106；tea-protocol lib 41→43）。
- **Phase 9 写工具阻塞临界区 + 单字符索引搜索**：
  - `tea-tools/src/{write,edit,revert,office}.rs`：`execute` 统一为 `spawn_blocking(move || X.run_blocking(&call, &ctx))`；原同步体作为 `run_blocking`，改用同步 `acquire_workspace_lock`（锁 + 读 + 账本校验 + 写盘 + 账本更新整段都在 blocking 线程）。`lock.rs` 删除不再使用的 `acquire_workspace_lock_async`。
  - `tea-search/src/index.rs`：`TokenPlan::SingleChar(char)`；`single_char_docs(chunks, c)` = `w:<c>` ∪ 所有含 `c` 的 `b:` bigram（`BTreeMap` 范围 `("b:"..)` 扫描）；`search()` 对含单字符 token 的查询**仅在**选中源（经 `session_filter`/去重后）全部已索引且新鲜（`!needs_sync`；已消失文件要求 manifest 无残留条目）时走索引路径且**不触发 sync**，否则回退 `scan_search(&selected, …)`；`tokenize.rs`/`scan.rs`/`lib.rs`/`search()` 文档同步。单字符查询现在与多字符查询一致，受 `MAX_CANDIDATE_DOCS` 候选上限约束。
  - 测试：`single_char_candidates_cover_single_char_lexeme_and_containing_bigrams`（单测）、`single_char_queries_use_fresh_index_and_match_scan`（ASCII/CJK/混合 token、字段与会话过滤、manifest 未被改写）、`single_char_query_falls_back_to_scan_when_source_is_stale_or_unindexed`、`single_char_fresh_query_takes_indexed_path_with_candidate_cap`（4000 候选截断证明走索引；过期后回退 scan）（tea-search lib 53→54，integration 23→26）。
- **Phase 10 文档同步**：`README.md`（会话 / 工具集 / 验证门禁 / LSP / 评测 / 性能段 + 新增「2026-12-31 性能与正确性审计修复」条目）、`RELEASE.md` 新增本轮小节、本记录 §9 收敛 + §4.2 更正 + 本 §12。

### 12.2 更正 §4.2 的用量描述

§4.2 初版写「`Usage` 一到手立即回调 `on_usage`」：该状态会把 Anthropic 的拆分 usage 事件（`message_start` input + `message_delta` output）各写一条 `usage/reported`，导致重复计数且后一条以 0 覆盖 input。已按 §12.1 Phase 7 改为 `UsageAccumulator` 合并后每次请求只写一条。

### 12.3 验证（本轮最终，真实执行；独立 `TEA_CONFIG_DIR`、`--offline --locked`）

- `cargo check --offline --locked --workspace --all-targets` → exit 0
- `cargo clippy --workspace --all-targets --offline --locked -- -D warnings` → exit 0（0 warning）
- 改动文件 `rustfmt --edition 2021 --config-path rustfmt.toml --config skip_children=true --check` → exit 0
- `cargo test --all-targets --no-fail-fast` 分四批：
  - 核心批（tea-protocol / tea-tools / tea-core / tea-bus / tea-team / tea-trace / tea-search / tea-lsp / tea-llm / tea-workspace / tea-session / tea-rpc / tea-orchestrator / tea-xtask）：**1236 passed / 0 failed / 4 ignored**（tea-core 245+19、tea-tools 227+39、tea-search 54+26、tea-orchestrator 27、tea-xtask 41 等；tea-search doctest 1 项在 `cargo test -p tea-search` 中通过）
  - tea-cli（`--bin te --tests`：audit_cli / mcp_commands / orchestrator_cli / plugin_wiring / properties_cli / sessions_cli / taint_cli / team_cli / tui_smoke；先构建了 `tea-fake-mcp` / `tea-fake-dap` / `tea-fake-lsp`）：**136 passed / 0 failed**
  - tea-native（`--bin tea-native`）：**317 passed / 0 failed / 13 ignored**
  - 其余 crate（tea-mcp / config / policy / context / ptc / ext / agents / dap / capture / market / office / cua / host / eval / runner / layout）：**572 passed / 0 failed / 1 ignored**
  - 合计：**2261 passed / 0 failed / 18 ignored**（忽略项为原有 ignored 性能基准等，未运行）
- `cargo xtask docs-check` → PASS 7/7；`cargo xtask license-check` → PASS（32 workspace members，3 条例外）

### 12.4 仍未做 / 暂缓（§9 更新后剩余）

- 性能基准对比、`cargo xtask perf-check`（release 基准）、真实付费模型 A/B 仍未运行（遵守用户要求）；收紧后的 `budgets.json` 未实测。
- §9 第 1 条（磁盘倒排改二进制 / mmap）、第 3 条（Trace 后台分页加载 / 虚拟化）、第 4 条（编辑器按行增量 galley / 虚拟化）、第 5 条（LSP `references`/`rename`/`codeAction` 语义工具、debounce 等）、第 7 条（`[profile.dist]`）、第 8 条（自定义 Tool 动态 `spec()` 需重新注册刷新快照）、第 11 条（预算未本机 release 验证）。
