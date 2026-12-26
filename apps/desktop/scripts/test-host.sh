#!/usr/bin/env bash
# Run the desktop host unit tests with the same environment as build-host.sh.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=/dev/null
source "$here/env.sh"
cd "$here/../src-tauri"
exec cargo test --offline "$@"
