//! Embed the application icon into the Windows executable (so Explorer, shortcuts and
//! the taskbar show the Tessera icon). Uses GNU `windres` (override with $WINDRES);
//! if it is unavailable the build still succeeds without the resource.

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
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "C:/msys2-binutils/extract/mingw64/bin/windres.exe".to_string());
    let mut cmd = std::process::Command::new(&windres);
    cmd.args(["tessera.rc", "-O", "coff", "-o", &res]);
    // windres shells out to `gcc -E`; the Rust GNU toolchain's gcc has no cc1, so a
    // pass-through preprocessor shim (C:/rust-res-tools/bin/gcc.bat) is put first on PATH
    // when it exists. The .rc file needs no real preprocessing.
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
