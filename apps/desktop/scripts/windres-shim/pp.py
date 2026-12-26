"""Minimal pass-through preprocessor shim for GNU windres.

windres shells out to `gcc -E ...` to preprocess .rc files. The Rust GNU
toolchain bundles a gcc that lacks cc1, and the generated Tauri resource.rc is
already preprocessed (no #include/#define), so a pass-through is sufficient.
"""
import sys

args = sys.argv[1:]
inp = None
out = None
i = 0
while i < len(args):
    a = args[i]
    if a == "-o" and i + 1 < len(args):
        out = args[i + 1]
        i += 2
        continue
    if a.startswith("-o") and len(a) > 2:
        out = a[2:]
    elif not a.startswith("-"):
        inp = a
    i += 1
if inp is None:
    sys.exit(1)
data = open(inp, "rb").read()
if out:
    open(out, "wb").write(data)
else:
    sys.stdout.buffer.write(data)
