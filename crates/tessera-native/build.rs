//! Embed the application icon into the Windows executable (so Explorer, shortcuts and
//! the taskbar show the Tessera icon). Uses GNU `windres` (override with $WINDRES);
//! if it is unavailable the build still succeeds without the resource.

/// Locate `windres`: explicit `$WINDRES`, then `$PATH`, then a few common MinGW/MSYS2
/// install locations (so the repo carries no machine-specific default path).
fn find_windres() -> Option<String> {
    if let Ok(v) = std::env::var("WINDRES") {
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in ["windres.exe", "windres"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand.to_string_lossy().to_string());
                }
            }
        }
    }
    for cand in [
        "C:/msys2/mingw64/bin/windres.exe",
        "C:/msys64/mingw64/bin/windres.exe",
        "C:/msys2-binutils/extract/mingw64/bin/windres.exe",
        "C:/mingw64/bin/windres.exe",
    ] {
        if std::path::Path::new(cand).is_file() {
            return Some(cand.to_string());
        }
    }
    None
}

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=tessera.rc");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let out_dir = match std::env::var("OUT_DIR") {
        Ok(v) => v,
        Err(_) => return,
    };
    let res = format!("{out_dir}/tessera-icon.o");
    let Some(windres) = find_windres() else {
        println!("cargo:warning=windres not available; building without the embedded exe icon");
        return;
    };
    let mut cmd = std::process::Command::new(&windres);
    cmd.args(["tessera.rc", "-O", "coff", "-o", &res]);
    // windres shells out to `gcc -E`; some GNU toolchains ship a gcc without cc1, so a
    // pass-through preprocessor shim (C:/rust-res-tools/bin/gcc.bat, if present) is put
    // first on PATH. The .rc file needs no real preprocessing.
    if std::path::Path::new("C:/rust-res-tools/bin/gcc.bat").is_file() {
        if let Ok(path) = std::env::var("PATH") {
            cmd.env("PATH", format!("C:\\rust-res-tools\\bin;{path}"));
        }
    }
    match cmd.status() {
        Ok(status) if status.success() && std::path::Path::new(&res).is_file() => {
            println!("cargo:rustc-link-arg={}", res.replace('\\', "/"));
        }
        _ => {
            println!("cargo:warning=windres not available; building without the embedded exe icon");
        }
    }
}
