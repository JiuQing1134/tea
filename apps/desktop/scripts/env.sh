# Shared environment for building/testing the desktop host on this machine.
# Source it from bash: `. scripts/env.sh`
#
# Why this is needed:
#   * rustup GNU toolchain + C:/rust-gnu sysroot + C:/rust-dlltool (see ../../README.md)
#   * tauri-build compiles the Windows resource file (icon + manifest) with GNU
#     `windres`, which the rustup toolchain does not ship. A windres extracted
#     from MSYS2 binutils lives at C:/msys2-binutils/extract/mingw64/bin/windres.exe
#     and is passed via $RC.
#   * that windres runs `gcc -E` as its preprocessor; the bundled gcc has no cc1,
#     so a pass-through gcc.bat (scripts/windres-shim/pp.py) is placed in
#     C:/rust-res-tools/bin. The generated resource.rc needs no real preprocessing.
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SHIM_DIR="${TESSERA_RES_SHIM_DIR:-C:/rust-res-tools}"
if [ ! -f "$SHIM_DIR/bin/gcc.bat" ]; then
  mkdir -p "$SHIM_DIR/bin"
  pp_win="$(cygpath -w "$_here/windres-shim/pp.py" 2>/dev/null || echo "$_here/windres-shim/pp.py")"
  printf '@echo off\r\n@python "%s" %%*\r\n' "$pp_win" > "$SHIM_DIR/bin/gcc.bat"
fi
# IMPORTANT: convert the shim dir to a POSIX path before putting it on PATH.
# A Windows-style entry like `C:/rust-res-tools/bin` is split by MSYS at the
# colon (`C:` + `/rust-res-tools/bin`) and mangled when exported to native
# processes (cmd / windres could not find `gcc`), which broke the release
# resource compilation (tauri-winres -> windres -> gcc).
SHIM_POSIX="$(cygpath -u "$SHIM_DIR" 2>/dev/null || echo "$SHIM_DIR")"
export PATH="$SHIM_POSIX/bin:/c/rust-gnu/bin:/c/rust-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin:/c/rust-dlltool:/c/msys2-binutils/extract/mingw64/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-C:/tessera-target}"
export RC="${RC:-C:/msys2-binutils/extract/mingw64/bin/windres.exe}"
unset RUSTFLAGS RUSTUP_TOOLCHAIN
