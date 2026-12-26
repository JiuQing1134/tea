#!/usr/bin/env bash
# Build the Tessera desktop host (Tauri 2) offline on this Windows GNU-toolchain
# machine. Extra arguments are forwarded to cargo (e.g. --release, -v).
# Environment (PATH / RC / windres shim) is set up in scripts/env.sh.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
# shellcheck source=/dev/null
source "$here/env.sh"

if [ ! -f "$RC" ]; then
  echo "windres not found at RC=$RC — set RC to a GNU windres executable (see scripts/env.sh)" >&2
  exit 1
fi

echo "[1/2] building tessera CLI sidecar…"
(cd "$repo" && cargo build --offline -p tessera-cli "$@")

echo "[2/2] building Tauri desktop host (embeds ../dist + icons/icon.ico)…"
cd "$here/../src-tauri"
cargo build --offline "$@"
echo "done. Run: TESSERA_BIN=\"$CARGO_TARGET_DIR/debug/tessera.exe\" \"$CARGO_TARGET_DIR/debug/tessera-desktop.exe\""
