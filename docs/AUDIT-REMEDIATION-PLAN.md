# Tessera Audit Remediation Plan

Date: 2026-12-28

This plan tracks remediation of the Round 30 independent audit. Correctness
and authority boundaries come before interface polish. External-model benchmark
runs that require credentials or private datasets are implemented as
reproducible gates; their results are never fabricated.

| ID | Status | Work package | Acceptance criteria |
|---|---|---|---|
| R1 | Done | Tool execution boundary | `verify` uses the same OS sandbox and cancellation path as shell; explicit `verify(commands=...)` and `debug` launches cannot inherit broad grants |
| R2 | Done | Streaming protocol fail-closed | Invalid/truncated tool-call JSON never executes; unexpected EOF retries; `finish_reason=length` continues or fails safely |
| R3 | Done | Path containment | Dangling symlinks and symlinked parent components cannot escape the workspace in agent tools, patches, Office writes, or the native editor |
| R4 | Done | DeepSeek usage accounting | Provider usage is normalized to disjoint uncached/cache fields; context calibration, cost, cache rate, and A/B summaries use the normalized values |
| R5 | Done | Cancellation and bounded resources | Foreground shell/verify stop promptly; stdout/stderr have hard capture limits; session switches wait for or terminate the old sidecar |
| R6 | Done | Orchestrator and desktop Task flow | Store updates are serialized across threads/processes with unique atomic temp files; desktop exposes Diff, Apply, Cleanup, and Steer |
| R7 | Done | Editor data safety | Dirty tabs/window close require confirmation; stale buffers cannot overwrite external changes; dirty drafts are recoverable |
| R8 | Done | Security state management | Desktop can clear taint and revoke persisted grants; third-party plugins install disabled; hooks receive a minimal environment |
| R9 | Done | DeepSeek-facing UX | Assistant Markdown/code blocks render cleanly; Ctrl+P/O/Shift+F have scoped search; Esc behavior works; narrow layout is reachable; non-Windows folder picker works |
| R10 | Done | Accessibility and contrast | AccessKit is enabled, custom controls expose labels, and default/light palettes meet WCAG AA for normal text |
| R11 | Done | Persistence and credentials | Event-log write failures fail closed; private config writes are atomic; provider keys are not accepted over public plaintext HTTP |
| R12 | Done | Evaluation and engineering gates | Cluster-aware benchmark statistics and cost-adjusted metrics exist; fmt/clippy/dependency audit/macOS CI gates are configured; docs and checksums are consistent |

## Verification

Each work package adds targeted unit/integration tests. The final gate is:

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo xtask release-check
```

## 2026-12-28 verification record

- `cargo +stable fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: passed.
- `cargo test --workspace --all-targets --locked`: 566 passed, 0 failed.
- `tessera-eval`: 22/22 mock scenarios passed.
- `cargo xtask release-check`: `RELEASE CHECK PASSED` (566 workspace tests,
  22 eval scenarios, CLI smoke, and 38 native tests).
- `git diff --check`: passed.
- GitHub Actions now runs formatting, workspace tests on Windows/Linux/macOS,
  Clippy with warnings denied, and RustSec audit. Those jobs are configured but
  have not been executed by GitHub Actions from this local workspace.

### RustSec audit

The first local scan (cargo-audit 0.23.0, 1,695 advisories) found `zip 2.4.2`
behind six patched extraction/AES vulnerabilities, `zbus 5.19.0` behind one
denial-of-service advisory, and two warnings in `lru 0.12.5`. The first pass
also found `paste`, which disappeared during dependency resolution.

The project now uses:

- `zip 9.10.1`; the ZIP 9 fallible filename API is propagated as an error and
  cannot silently skip a malformed Office entry.
- `ratatui 0.30.2`, which moves the CLI to patched `lru 0.18.5`.

The remaining audit has no advisories applicable after the documented upstream
exception, and `cargo audit --ignore RUSTSEC-2026-0724` exits successfully.
`RUSTSEC-2026-0724` is `zbus 5.19.0` on Linux through
`eframe -> egui-winit -> accesskit_winit -> accesskit_unix`. The newest
`accesskit_unix` (0.24.2, checked 2026-12-28) and AccessKit `main` still require
`zbus ^5.19`; the fix exists only in `zbus >=6.9.0`. Disabling AccessKit would
remove the dependency but would violate R10, so CI keeps AccessKit and passes
the single advisory ID to the audit action. The workflow comment requires
removing the exception as soon as AccessKit adopts `zbus >=6.9`.

Current warnings are informational/unmaintained notices without a fix:
`ttf-parser`, `zbus_names`, `zvariant`, and `zvariant_derive`. The latter three
belong to the same AccessKit Linux dependency chain and will be revisited with
the `zbus` upgrade.

Real DeepSeek/frontier-model benchmark runs still require credentials and
private task data; no result was fabricated or copied into this remediation.
Existing release installers predate these source changes and must be rebuilt
before distribution. Code signing remains externally blocked because no trusted
certificate is available.
