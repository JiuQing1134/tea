#!/usr/bin/env bash
# Release-candidate gate: runs every offline verification step.
# Usage: bash scripts/release-check.sh   (from the tessera repo root or anywhere)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

export PATH="/c/rust-gnu/bin:/c/rust-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin:/c/rust-dlltool:$PATH"
# Make cargo/rust-analyzer and npm-global servers (pyright-langserver) visible to
# the test binaries so real-LSP integration tests run when they are installed
# (they auto-skip otherwise).
export PATH="$HOME/.cargo/bin:$PATH"
if [ -n "${APPDATA:-}" ] && command -v cygpath >/dev/null 2>&1; then
  APP_POSIX="$(cygpath -u "$APPDATA" 2>/dev/null || true)"
  [ -n "$APP_POSIX" ] && [ -d "$APP_POSIX/npm" ] && export PATH="$APP_POSIX/npm:$PATH"
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-C:/tessera-target}"
unset RUSTFLAGS RUSTUP_TOOLCHAIN || true

step() { echo; echo "=== $* ==="; }

step "cargo test --offline --workspace"
TEST_LOG="$(mktemp)"
cargo test --offline --workspace > "$TEST_LOG" 2>&1 || true
grep -E "^(test result: (ok|FAILED)|error|warning)" "$TEST_LOG" | grep -v "test result: ok. 0 passed" || true
if grep -qE 'FAILED|^error' "$TEST_LOG"; then echo "workspace tests failed (see $TEST_LOG)"; exit 1; fi
PASSED="$(grep -oE 'test result: ok\. [0-9]+ passed' "$TEST_LOG" | awk '{s+=$4} END {print s+0}')"
echo "workspace tests: $PASSED passed, 0 failed"
rm -f "$TEST_LOG"

step "tessera-eval (mock scenarios)"
cargo run --offline -q -p tessera-eval > /tmp/tessera_eval_report.md
head -5 /tmp/tessera_eval_report.md
if grep -q "failed: 0" /tmp/tessera_eval_report.md; then echo "eval: all scenarios passed"; else echo "eval: failures present"; exit 1; fi

step "build tessera CLI"
cargo build --offline -q -p tessera-cli
BIN="$CARGO_TARGET_DIR/debug/tessera.exe"
[ -x "$BIN" ] || BIN="$CARGO_TARGET_DIR/debug/tessera"
"$BIN" --version

step "CLI smoke (mock provider, temp workspace/config)"
TMPD="$(mktemp -d)"
mkdir -p "$TMPD/cfg" "$TMPD/ws"
export TESSERA_CONFIG_DIR="$TMPD/cfg"
SMOKE_OUT="$( cd "$TMPD/ws" && "$BIN" run --provider mock --task "hello" --no-plan --no-verify )"
grep -q "mock done" <<<"$SMOKE_OUT"
SMOKE_OUT="$( cd "$TMPD/ws" && "$BIN" doctor )"
grep -q "sandbox:" <<<"$SMOKE_OUT"
SMOKE_OUT="$( cd "$TMPD/ws" && printf 'hello\n/status\n/quit\n' | "$BIN" tui --provider mock --no-plan --no-verify )"
grep -q "\[finished" <<<"$SMOKE_OUT"
# sessions export: self-contained offline HTML for the newest session.
SMOKE_OUT="$( cd "$TMPD/ws" && "$BIN" sessions list --json )"
SID="$( printf '%s' "$SMOKE_OUT" | python -c "import json,sys; rows=[r for r in json.load(sys.stdin) if r.get('first_prompt')]; print(rows[0]['session'] if rows else '')" )"
if [ -z "$SID" ]; then echo "sessions list: no session with a prompt found"; exit 1; fi
SMOKE_OUT="$( cd "$TMPD/ws" && "$BIN" sessions export "$SID" --json )"
grep -q '"out"' <<<"$SMOKE_OUT"
grep -q "<!doctype html>" "$TMPD/ws/.tessera/exports/$SID.html"
grep -q "Tessera session export" "$TMPD/ws/.tessera/exports/$SID.html"
if grep -q "<script" "$TMPD/ws/.tessera/exports/$SID.html"; then echo "export must not contain scripts"; exit 1; fi
echo "sessions export: ok ($SID)"
( cd "$TMPD/ws" && "$BIN" ab --provider mock --json | python -c "import json,sys; d=json.load(sys.stdin); assert len(d['arms'])==28 and d['repeat']==1 and d['paired']['pairs']==14 and d['paired']['both_fail']==14, d" )
set +e
( cd "$TMPD/ws" && env -u DEEPSEEK_API_KEY -u TESSERA_API_KEY -u OPENAI_API_KEY "$BIN" ab --provider deepseek >/dev/null 2>&1 )
AB_CODE=$?
set -e
if [ "$AB_CODE" != "2" ]; then echo "ab without API key should exit 2, got $AB_CODE"; exit 1; fi
rm -rf "$TMPD"
echo "cli smoke: ok"

step "desktop frontend node --test"
( cd apps/desktop && node --test 2>&1 | grep -E "^ℹ (tests|pass|fail)" )

step "desktop host tests (scripts/test-host.sh)"
( cd apps/desktop && bash scripts/test-host.sh 2>&1 | tail -3 )

echo
echo "RELEASE CHECK PASSED"
