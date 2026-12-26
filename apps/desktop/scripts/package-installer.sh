#!/usr/bin/env bash
# Package the Tessera desktop app as a Windows NSIS installer, bundling the
# `tessera` CLI sidecar next to the desktop executable (Tauri externalBin).
# Requires network for npx @tauri-apps/cli and the NSIS download.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
desktop="$(cd "$here/.." && pwd)"
repo="$(cd "$desktop/../.." && pwd)"
# shellcheck source=/dev/null
source "$here/env.sh"

triple="x86_64-pc-windows-gnu"
echo "[1/3] building release CLI sidecar…"
(cd "$repo" && cargo build --release -p tessera-cli)

echo "[2/3] staging sidecar as externalBin…"
mkdir -p "$desktop/src-tauri/binaries"
cp "$CARGO_TARGET_DIR/release/tessera.exe" "$desktop/src-tauri/binaries/tessera-$triple.exe"

echo "[3/3] tauri build --bundles nsis…"
cd "$desktop"
npx --yes @tauri-apps/cli@2.13.1 build --bundles nsis

mkdir -p "$desktop/release"
cp "$CARGO_TARGET_DIR/release/bundle/nsis/Tessera_0.1.0_x64-setup.exe" "$desktop/release/"
(cd "$desktop/release" && sha256sum Tessera_0.1.0_x64-setup.exe | tee SHA256SUMS.txt)
echo "installer: $desktop/release/Tessera_0.1.0_x64-setup.exe"
