# Native performance instrumentation and budgets

This directory holds the performance budget for the native desktop UI (`tea-native`):
[`budgets.json`](budgets.json) is enforced by `cargo xtask perf-check` against the headless
frame benchmarks in `crates/tea-native/src/perf_bench.rs`. Budgets are a **generous
regression guard, not an SLA**: every threshold carries 5x/6x headroom over the measured
baseline so CI noise does not fail the gate, while a real order-of-magnitude regression does.

## What is measured

### 1. App startup and frame metrics (`TEA_PERF=1`)

`crates/tea-native/src/perf.rs` keeps a `PerfMetrics` value on `NativeApp` (`app.perf`). It is
always collected (a few floating-point adds per frame) and is cheap enough for production;
verbose `PERF app ...` log lines are printed **only** when the `TEA_PERF` environment variable
is truthy (`1`, `true` or `on`, case-insensitive; see `perf::parse_truthy`). Startup marks:

- `perf::mark_process_start()` is the first statement of `main()` (process start instant,
  stored in a `OnceLock`).
- `PerfMetrics::new()` at entry of `NativeApp::with_ctx_in` (`app_start`).
- `mark_fonts_done()` right after `fonts::install`.
- `mark_app_built()` right before the app is returned.
- `ui::draw` wraps the whole frame: it times `draw_inner` and calls
  `app.perf.record_frame(elapsed)` — so the eframe loop, the headless UI tests and
  `perf_bench` all count frames.

With `TEA_PERF=1`, a real launch prints:

```text
PERF app startup: fonts=12.34ms app_built=45.67ms first_draw=58.90ms first_frame=12.345ms
PERF app frames=300 avg=0.456ms max=3.210ms
...
PERF app summary: frames=1234 total=456.789ms avg=0.370ms max=3.210ms fonts=12.34ms app_built=45.67ms first_draw=58.90ms uptime=7890.12ms
```

- The `startup` line is printed once, on the first drawn frame (`first_frame` is that frame's
  own duration; `first_draw` is time from app start to the end of that frame).
- The `frames` line is printed every 300 frames.
- The `summary` line is printed from `eframe::App::on_exit` (`log_summary`).

The same numbers are exposed without any env var through `NativeApp::ui_snapshot()` under the
keys `frames`, `frame_ms_last`, `frame_ms_max`, `frame_ms_avg`, `startup_fonts_ms`,
`startup_app_built_ms` and `startup_first_draw_ms` (the startup keys are `null` until
measured). `crates/tea-native/src/ui_tests/perf.rs` asserts them against the headless harness.

Note: `perf_bench` constructs many `NativeApp` instances; if `TEA_PERF=1` is exported while
running the benchmarks, those instances print extra `PERF app ...` lines. The xtask parser
ignores them (they carry no `frames=N min=.. median=.. p90=.. max=..` signature), but leave
`TEA_PERF` unset for `perf-check` to keep the output clean.

### 2. Headless `perf_bench` scenarios

`crates/tea-native/src/perf_bench.rs` drives the real `ui::draw` through a synthetic
`egui::Context` (no OS window, mouse or keyboard) in an isolated temp config dir, settles the
startup worker, warms up 2–3 frames, then samples 20–30 frames and prints:

```text
PERF <label>: frames=N min=Xms median=Yms p90=Zms max=Wms
```

Additional `PERF <label> input: ...` lines record the fixture size for context and
`PERF truncate_width[...]` lines come from the `truncate_width` microbench; both are
diagnostic and ignored by the budget gate.

| Label | Scenario |
| --- | --- |
| `agents_page` | Settings → Agents page with the agent catalog |
| `control_empty_chat` | Control: empty chat (welcome screen + chrome + composer), no items |
| `diff_tab` | Diff tab with a 1200-line synthetic before/after diff and 4000 events |
| `tool_cards` | Chat timeline with five tool preview cards (~54 KiB total) |
| `tool_card_code_rust_16kb` | Single tool card: ~16 KiB numbered Rust read preview |
| `tool_card_code_json_8kb` | Single tool card: ~8 KiB numbered JSON preview |
| `tool_card_diff_9kb` | Single tool card: ~9 KiB unified diff preview |
| `tool_card_text_11kb` | Single tool card: ~11 KiB plain shell output |
| `tool_card_markdown_10kb` | Single tool card: ~10 KiB Markdown preview |
| `markdown_chat` | Four assistant Markdown messages (~24 KiB, file links resolved) |
| `editor_200kb_idle` | Idle editor on a generated ~200 KiB Rust source file |
| `editor_500kb_idle` | Idle editor on a generated ~500 KiB (512,082 B) Rust source file — near the 512 KiB read cap |
| `editor_200kb_typing` | Per-keystroke frames on the focused ~200 KiB editor: 3 warm-up + 30 timed frames, each fed a synthetic `egui::Event::Text` character (33 characters total, asserts every event reaches the buffer) |
| `trace_view` | Agent Trace viewer with 200 synthetic records (one large + 199 medium) |
| `trace_search` | Agent Trace viewer with 200 records and query `needle` (**filter cache pre-warmed**: measures cached-filter frame drawing, NOT cold search latency) |

### 3. `budgets.json` and the `perf-check` gate

[`budgets.json`](budgets.json) schema:

```json
{ "schema": 1, "budgets": { "<label>": { "max_median_ms": 8.0, "max_p90_ms": 12.0 } } }
```

- `schema` must be `1`; `budgets` must be a non-empty object.
- Each budget object accepts only `max_median_ms` and/or `max_p90_ms` (non-negative finite
  numbers; at least one is required).
- **Strict label coverage**: every `PERF <label>: frames=...` sample emitted by `perf_bench`
  must have a budget entry, and every budget entry must correspond to an emitted sample.
  Adding, renaming or removing a scenario therefore requires updating `budgets.json` in the
  same change.
- The gate fails when a sample's `median` exceeds `max_median_ms` or its `p90` exceeds
  `max_p90_ms`. `--report-only` prints the table, annotates missing budgets and lists
  violations without failing.

`cargo xtask perf-check` (in `crates/tea-xtask/src/main.rs`) runs the release benchmarks and
parses the `PERF` lines with `parse_perf_line` (labels may contain spaces; lines without the
`frames/min/median/p90/max` token set are ignored). It fails fast if `budgets.json` is missing
or malformed.

Budget formula (measured values from the two release baseline runs, taking the higher of the
two for each statistic, tightened on 2026-12-31 after the audit found the old 4 ms/6 ms floors
permitted 20–60x regressions on sub-millisecond scenarios):

- `max_median_ms` ≈ round **up** to a simple human value of `max(0.75, measured_median * 3.0)`.
- `max_p90_ms` ≈ round **up** to a simple human value of `max(1.0, measured_p90 * 2.5)`.
- Simple human values use 0.25–0.5 ms steps below 1 ms, 0.5 ms steps up to 10 ms, 5–10 ms
  steps for larger budgets, rather than a 4 ms/6 ms hard floor.
- `trace_search` remains a cached-filter frame scenario. Cold trace search (`TraceSearchQuery`)
  is guarded by deterministic unit/behavior tests rather than an uncalibrated wall-clock SLA.

Baseline at the time the budgets were written (max of two release runs, milliseconds):

| Label | measured median | measured p90 | `max_median_ms` | `max_p90_ms` |
| --- | ---: | ---: | ---: | ---: |
| `agents_page` | 0.550 | 1.556 | 2.0 | 4.0 |
| `control_empty_chat` | 0.236 | 0.249 | 0.75 | 1.0 |
| `diff_tab` | 0.205 | 0.217 | 0.75 | 1.0 |
| `editor_200kb_idle` | 0.304 | 4.132 | 1.0 | 10.5 |
| `editor_200kb_typing` | 32.017 | 44.202 | 100.0 | 120.0 |
| `editor_500kb_idle` | 0.411 | 29.323 | 1.5 | 75.0 |
| `markdown_chat` | 1.899 | 2.405 | 6.0 | 6.5 |
| `tool_card_code_json_8kb` | 0.227 | 0.272 | 0.75 | 1.0 |
| `tool_card_code_rust_16kb` | 0.248 | 2.202 | 0.75 | 6.0 |
| `tool_card_diff_9kb` | 0.224 | 0.249 | 0.75 | 1.0 |
| `tool_card_markdown_10kb` | 0.676 | 1.017 | 2.5 | 3.0 |
| `tool_card_text_11kb` | 0.187 | 0.214 | 0.75 | 1.0 |
| `tool_cards` | 1.277 | 1.417 | 4.0 | 4.0 |
| `trace_search` | 0.665 | 6.399 | 2.0 | 16.0 |
| `trace_view` | 0.585 | 6.470 | 2.0 | 16.5 |

Cargo runs the ignored benchmark tests in parallel, so `p90` on the sub-millisecond idle
scenarios still reflects occasional CPU contention with the heavy scenarios running at the
same time (the 2.5x p90 headroom absorbs ordinary CI noise; manual diagnostic runs can pass
`--test-threads=1`).

### 4. CI

`.github/workflows/perf.yml` runs on pull requests targeting `main`, weekly
(`cron: "17 3 * * 1"`) and on manual `workflow_dispatch` on `windows-latest` with Rust
1.101.0: `cargo fetch --locked` followed by `cargo xtask perf-check`.

### 5. Other benchmarks in the workspace (not gated by `budgets.json`)

These ad-hoc benchmarks exist but are not part of `perf-check` and have no budget entries:

Six `#[ignore = "perf bench: run explicitly"]` tests:

- `tea-context`: `prompt::tests::perf_bench_prompt_assembly` (`crates/tea-context/src/prompt.rs`)
- `tea-core`: `kernel_tests::perf_bench_prompt_turn` (`crates/tea-core/src/kernel_tests.rs`)
- `tea-native`: `state::tests::perf_bench_stream_delta_quadratic` (`crates/tea-native/src/state.rs`;
  its name matches the `perf_bench` test filter, so it also runs during `perf-check`, but it
  prints `task_delta ...` timings rather than a `PERF` budget line)
- `tea-tools`: `grep::tests::perf_bench_grep_case_insensitive_2mb`
- `tea-tools`: `shell::tests::perf_bench_shell_phases`
- `tea-tools`: `shell::tests::perf_bench_foreground_output`

Three standalone `harness = false` bench targets (release only; they return immediately under
`debug_assertions` so `cargo test --all-targets` stays a no-op):

- `tea-protocol`: `benches/redact.rs` (`redact` secret redaction engine)
- `tea-tools`: `benches/glob.rs` (`glob_match` over 20k paths)
- `tea-trace`: `benches/trace_store.rs` (trace store append/read/search)

## Exact commands

Run the release benchmark suite and print the `PERF` lines (from the repository root; on
Windows with the GNU toolchain put the toolchain and `dlltool` on `PATH` first):

```sh
cargo test --release --offline -p tea-native perf_bench -- --ignored --nocapture
```

Run the budget gate (builds and runs the release benchmarks, then checks every sample
against `docs/perf/budgets.json`):

```sh
cargo xtask perf-check
# equivalent without the repo alias:
cargo run --offline -q -p tea-xtask -- perf-check
# report measurements and budget violations without failing the exit status:
cargo xtask perf-check --report-only
```

Measure a real launch (startup milestones + frame timings on stderr/stdout):

```sh
TEA_PERF=1 cargo run --release --offline -p tea-native
```

The non-gated benchmarks:

```sh
cargo test --release --offline -p tea-context perf_bench_prompt_assembly -- --ignored --nocapture
cargo test --release --offline -p tea-core perf_bench_prompt_turn -- --ignored --nocapture
cargo test --release --offline -p tea-native perf_bench_stream_delta_quadratic -- --ignored --nocapture
cargo test --release --offline -p tea-tools perf_bench_grep_case_insensitive_2mb -- --ignored --nocapture
cargo test --release --offline -p tea-tools perf_bench_shell_phases -- --ignored --nocapture
cargo test --release --offline -p tea-tools perf_bench_foreground_output -- --ignored --nocapture
cargo bench --offline -p tea-protocol --bench redact
cargo bench --offline -p tea-tools --bench glob
cargo bench --offline -p tea-trace --bench trace_store
```

## Refreshing budgets after an intentional regression

When a change deliberately makes a measured path slower (for example, adding a feature to a
tool card or the editor), re-baseline the affected labels in the same change:

1. Run `cargo test --release --offline -p tea-native perf_bench -- --ignored --nocapture`
   twice on a quiet machine and note the higher `median` and `p90` for each changed label.
2. For each changed label compute `max(4.0, median * 5.0)` and `max(6.0, p90 * 6.0)`, round
   each **up** to the next friendly number (`1, 1.5, 2, 2.5, 3, 4, 5, 6, 8` × 10^n), and update
   that label in `docs/perf/budgets.json` (update the baseline table in this README too). Do
   not lower an existing budget just because a machine measured faster; budgets only move
   when a regression or an intentional improvement justifies it.
3. If a scenario label was added, renamed or removed, add/rename/remove its entry in the same
   change — `perf-check` requires exact label set equality between emitted samples and
   `budgets.json`.
4. Run `cargo xtask perf-check` and confirm `perf-check: PASS (N samples within budgets)`.

## Known limitations

- **Editor body is a single whole-buffer cached galley.** The editor caches one syntax
  highlight + egui galley for the entire buffer keyed on exact text; an unchanged buffer is
  nearly free (`editor_200kb_idle`, `editor_500kb_idle`), but any keystroke invalidates the
  cache and re-highlights/re-lays out the whole buffer on that frame. `editor_200kb_typing`
  measures exactly that per-keystroke cost (in release on the order of tens of milliseconds
  at 200 KB), and the typing scenario also includes the crash-recovery draft write the editor
  performs on edit.
- **Virtualized views are trace / chat / diff (and the editor gutter).** The Agent Trace
  list/detail pane, the chat timeline and diff views render only visible rows, and the editor
  line-number gutter loops only the visible `first..last` range; the editor text body itself
  is not virtualized.
- **512 KiB read cap.** `tea_host::fsops::MAX_READ_BYTES` is 512 KiB (`512 * 1024` bytes).
  Files larger than that are read truncated and opened **read-only** (the editor disables the
  text widget, shows a truncation hint, and saving is refused); `editor_500kb_idle` stays just
  under the cap, and `ui_tests/perf.rs` verifies a 600 KiB file is truncated and read-only.
- **Headless numbers are not end-to-end frame times.** `perf_bench` and `ui_tests` drive
  `ui::draw` with synthetic egui input and no window/GPU rasterization (glow), so they measure
  layout/paint-list cost on the CPU only. Use `TEA_PERF=1` on a real launch for wall-clock
  startup and frame metrics.
- **Parallel test execution.** All ignored `perf_bench` tests share one test binary and run
  concurrently under `cargo test`; `p90` on cheap idle scenarios includes contention spikes,
  which is why the p90 budgets are much larger than the idle medians suggest.
- **Windows release stdout.** Release builds set `windows_subsystem = "windows"`, so a
  `TEA_PERF=1` launch from Explorer or an unredirected console may discard the `PERF app ...`
  lines. Redirect stdout (`TEA_PERF=1 target\release\tea-native.exe > perf.log 2>&1`) or use a
  debug build (`cargo run --offline -p tea-native`) to capture them; `ui_snapshot()` exposes the
  same metrics in-process regardless.

## 当前应用实测（2026-12-31，release 构建）

环境：Windows 11 / 1920×1080 @125%，`release/tea-native-x86_64-pc-windows-gnu.exe`（42,980,864 B，2026-12-31 构建自本仓库工作树；产物哈希见 `release/BUILD-INFO.json`）。每次使用全新临时 `TEA_CONFIG_DIR` + `TEA_BIN` 指向同批 release `te.exe`，设置 `TEA_PERF=1`，stdout 重定向到文件；窗口可见时间按进程启动到 `MainWindowHandle != 0` 轮询（10 ms 间隔）计时；空闲内存取启动约 3.5 s 后的 `WorkingSet64` / `PrivateMemorySize64`（Tea 主进程单进程，sidecar 另计）；随后 `CloseMainWindow` 退出以取得 `PERF app summary`。3 次结果：

| 运行 | 窗口可见 (ms) | 工作集 (MB) | 私有 (MB) | fonts (ms) | app_built (ms) | first_draw (ms) | first_frame (ms) | 空闲帧均值 (ms) |
|---|---|---|---|---|---|---|---|---|
| 1（冷） | 136 | 238.3 | 294.7 | 13.02 | 812.97 | 822.49 | 7.914 | 1.826 |
| 2 | 83 | 179.7 | 244.2 | 12.12 | 711.83 | 718.64 | 5.675 | 1.363 |
| 3 | 419 | 179.6 | 241.8 | 12.23 | 1298.31 | 1305.06 | 5.666 | 1.287 |

中位：窗口可见 136 ms；暖机工作集 179.7 MB；私有 244.2 MB；空闲帧 1.36 ms。说明：
- 窗口句柄在 eframe 创建窗口后即可见（远早于首帧绘制完成）；`first_draw`（约 0.72–1.31 s）包含 `with_ctx_in` 构建完整应用状态（字体/设置/图标等），是本机冷启动到首帧的完整耗时，二者不是同一指标。
- 单次运行 3.5 s 内约 16 帧（事件驱动重绘，空闲时接近不重绘）；`frames`/`frame_ms_*`/`startup_*` 同时通过 `ui_snapshot()` 暴露，可直接在无头测试或调试器中读取。
- 内存与旧 2026-12-27 构建（25.4 MB exe，工作集 189.7 MB / 私有 244.2 MB）基本持平；二进制增大主要来自功能与依赖增长，启动到窗口可见较旧记录（~536 ms）更快（测量方法不同，仅作量级参考）。
