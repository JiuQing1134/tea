# Shared environment for building/testing the Rust workspace on this machine's
# Windows GNU toolchain (no MSVC Build Tools installed).
# Source it from bash: `. scripts/env.sh`
#
#   * rustup GNU toolchain + C:/rust-gnu sysroot (ASCII path; GNU ld cannot read the
#     non-ASCII user profile path in the rustup registry)
#   * C:/rust-dlltool/winapi-libs holds extra GNU import libraries (winapi + windows-sys
#     imports) reachable through an ASCII path
#   * zig cc wrappers for tree-sitter C grammars are configured in .cargo/config.toml
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export PATH="/c/rust-gnu/bin:/c/rust-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin:/c/rust-dlltool:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-C:/tessera-target}"
unset RUSTFLAGS RUSTUP_TOOLCHAIN
