//! Cross-platform release packaging for Linux and macOS (`cargo xtask package-installer`)
//! plus GitHub Release upload (`cargo xtask release-upload <tag>`).
//!
//! Everything here is plain Rust with the standard library plus `sha2`/`serde_json`; external
//! tools already present on the GitHub-hosted runners (`tar`, `dpkg-deb`, `sips`, `iconutil`,
//! `hdiutil`, `codesign`, `gh`) are invoked only where they are the canonical native format
//! producer. No shell script files live in the repository.

#[cfg(not(windows))]
use crate::{exe_name, git_build_info, run_cargo, sha256_hex, step, target_dir};
use crate::{repo_root, tail, VERSION};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Platform key used in asset/manifest names (`linux` / `macos`).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn platform_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unix"
    }
}

/// Short architecture key matching the Windows `x64` naming (`x64` / `arm64`).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn arch_key() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Debian architecture token for the host architecture.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn deb_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "armhf",
        other => other,
    }
}

#[cfg(not(windows))]
fn run_tool(program: &str, args: &[&str], cwd: &Path) -> Result<(), String> {
    let out = Command::new(program).args(args).current_dir(cwd).output().map_err(|e| format!("failed to run {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program} {} failed ({}): {}", args.join(" "), out.status, tail(&String::from_utf8_lossy(&out.stderr), 1200).trim()));
    }
    Ok(())
}

/// dpkg-deb requires `DEBIAN/` and its files to be owned by root (via --root-owner-group)
/// with conservative modes; Windows-mounted filesystems may expose 0777 dirs, so normalise
/// the staged tree explicitly.
#[cfg(not(windows))]
fn normalize_deb_permissions(root: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fn walk(path: &Path) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.is_dir() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).map_err(|e| format!("chmod {}: {e}", path.display()))?;
            for entry in std::fs::read_dir(path).map_err(|e| format!("read_dir {}: {e}", path.display()))? {
                walk(&entry.map_err(|e| e.to_string())?.path())?;
            }
        } else if meta.is_file() {
            let mode = if path.components().any(|c| c.as_os_str() == "bin") { 0o755 } else { 0o644 };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|e| format!("chmod {}: {e}", path.display()))?;
        }
        Ok(())
    }
    walk(root)
}

#[cfg(not(windows))]
fn copy_into(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::copy(src, dst).map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    Ok(())
}

/// Write `release/SHA256SUMS-<platform>-<arch>.txt` and `release/BUILD-INFO-<platform>-<arch>.json`
/// for the given artifacts and print the checksum lines.
#[cfg(not(windows))]
fn write_platform_manifest(release_dir: &Path, platform: &str, arch: &str, artifacts: &[PathBuf]) -> Result<(), String> {
    let mut sum = String::new();
    let mut list = Vec::with_capacity(artifacts.len());
    for path in artifacts {
        let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| format!("invalid artifact name: {}", path.display()))?.to_string();
        let sha = sha256_hex(path)?;
        let bytes = std::fs::metadata(path).map(|m| m.len()).map_err(|e| format!("stat {}: {e}", path.display()))?;
        sum.push_str(&format!("{sha} *{name}\n"));
        list.push(serde_json::json!({"name": name, "bytes": bytes, "sha256": sha}));
    }
    let suffix = format!("{platform}-{arch}");
    std::fs::write(release_dir.join(format!("SHA256SUMS-{suffix}.txt")), &sum).map_err(|e| e.to_string())?;
    print!("{sum}");
    let (git_commit, git_dirty) = git_build_info();
    let built_at_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let info = serde_json::json!({
        "schema": 1,
        "version": VERSION,
        "platform": platform,
        "arch": arch,
        "built_at_unix": built_at_unix,
        "git_commit": git_commit,
        "git_dirty": git_dirty,
        "artifacts": list,
    });
    let text = serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?;
    std::fs::write(release_dir.join(format!("BUILD-INFO-{suffix}.json")), format!("{text}\n")).map_err(|e| e.to_string())?;
    println!(
        "BUILD-INFO-{suffix}.json: version={VERSION} platform={platform} arch={arch} git_commit={git_commit} git_dirty={git_dirty} ({} artifacts)",
        list.len()
    );
    Ok(())
}

/// Build release binaries and package the host Linux/macOS target into `release/`.
#[cfg(not(windows))]
pub(crate) fn package_unix() -> Result<(), String> {
    let root = repo_root();
    step("building release tea-cli + tea-native + tea-mcp-bridge");
    run_cargo(&["build", "--release", "-p", "tea-cli", "-p", "tea-native"])?;
    run_cargo(&["build", "--release", "-p", "tea-agents", "--bin", "tea-mcp-bridge"])?;

    let rel = target_dir()?.join("release");
    let release_dir = root.join("release");
    let platform = platform_key();
    let arch = arch_key();
    let stage_parent = release_dir.join("stage").join(format!("{platform}-{arch}"));
    let _ = std::fs::remove_dir_all(&stage_parent);
    std::fs::create_dir_all(&stage_parent).map_err(|e| format!("create {}: {e}", stage_parent.display()))?;

    let bins = [(rel.join(exe_name("te")), "te"), (rel.join(exe_name("tea-native")), "tea-native"), (rel.join(exe_name("tea-mcp-bridge")), "tea-mcp-bridge")];
    for (src, name) in &bins {
        if !src.is_file() {
            return Err(format!("missing built binary {} (did cargo build run?)", src.display()));
        }
        let _ = name;
    }

    if cfg!(target_os = "macos") {
        package_macos(&root, &release_dir, &stage_parent, &bins, arch)
    } else {
        package_linux(&root, &release_dir, &stage_parent, &bins, arch)
    }
}

#[cfg(not(windows))]
fn package_linux(root: &Path, release_dir: &Path, stage_parent: &Path, bins: &[(PathBuf, &str)], arch: &str) -> Result<(), String> {
    let version = VERSION;
    let dir_name = format!("Tea-{version}-linux-{arch}");
    let stage = stage_parent.join(&dir_name);
    std::fs::create_dir_all(&stage).map_err(|e| format!("create {}: {e}", stage.display()))?;
    for (src, name) in bins {
        copy_into(src, &stage.join(name))?;
    }
    copy_into(&root.join("LICENSE"), &stage.join("LICENSE"))?;
    copy_into(&root.join("README.md"), &stage.join("README.md"))?;

    let tar_out = release_dir.join(format!("Tea_{version}_linux_{arch}.tar.gz"));
    let _ = std::fs::remove_file(&tar_out);
    step(&format!("tar {}", tar_out.display()));
    run_tool("tar", &["-czf", &tar_out.to_string_lossy(), "-C", &stage_parent.to_string_lossy(), &dir_name], root)?;
    let mut artifacts = vec![tar_out];

    // Native package for Debian/Ubuntu when dpkg-deb is available on the runner.
    if cfg!(target_os = "linux") {
        let deb_out = release_dir.join(format!("Tea_{version}_linux_{arch}.deb"));
        let _ = std::fs::remove_file(&deb_out);
        let deb_root = stage_parent.join("debroot");
        let usr_bin = deb_root.join("usr/bin");
        let installed = (|| -> Result<(), String> {
            for (src, name) in bins {
                copy_into(src, &usr_bin.join(name))?;
            }
            copy_into(&root.join("LICENSE"), &deb_root.join("usr/share/doc/tea/copyright"))?;
            copy_into(&root.join("crates/tea-native/icons/icon-128.png"), &deb_root.join("usr/share/icons/hicolor/128x128/apps/tea.png"))?;
            std::fs::create_dir_all(deb_root.join("usr/share/applications")).map_err(|e| e.to_string())?;
            std::fs::write(
                deb_root.join("usr/share/applications/tea.desktop"),
                "[Desktop Entry]\nType=Application\nName=Tea\nComment=Tea coding agent harness and native desktop IDE\nExec=tea-native\nIcon=tea\nTerminal=false\nCategories=Development;IDE;\n",
            )
            .map_err(|e| e.to_string())?;
            let mut total = 0u64;
            for (src, _) in bins {
                total += std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            }
            let installed_kb = total.div_ceil(1024).max(1);
            std::fs::create_dir_all(deb_root.join("DEBIAN")).map_err(|e| e.to_string())?;
            let control = format!(
                "Package: tea\nVersion: {version}\nArchitecture: {}\nMaintainer: Muguet <49808196+JiuQing1134@users.noreply.github.com>\nInstalled-Size: {installed_kb}\nDepends: libc6, libgl1, libx11-6, libxcursor1, libxrandr2, libxi6, libxkbcommon0\nSection: devel\nPriority: optional\nHomepage: https://github.com/JiuQing1134/tea\nDescription: Tea coding agent harness and native desktop IDE\n Pure-Rust coding/office agent harness, CLI (te) and native desktop IDE (tea-native).\n",
                deb_arch()
            );
            std::fs::write(deb_root.join("DEBIAN/control"), control).map_err(|e| e.to_string())?;
            normalize_deb_permissions(&deb_root)?;
            Ok(())
        })();
        match installed {
            Ok(()) => {
                step(&format!("dpkg-deb {}", deb_out.display()));
                let deb_root_s = deb_root.to_string_lossy().to_string();
                let deb_out_s = deb_out.to_string_lossy().to_string();
                let built = run_tool("dpkg-deb", &["--root-owner-group", "--build", &deb_root_s, &deb_out_s], root);
                match built {
                    Ok(()) => artifacts.push(deb_out),
                    Err(e) => println!("note: skipping .deb (dpkg-deb unavailable or failed): {e}"),
                }
            }
            Err(e) => println!("note: skipping .deb staging: {e}"),
        }
    }

    write_platform_manifest(release_dir, "linux", arch, &artifacts)?;
    for path in &artifacts {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        println!("package: {} ({size} bytes)", path.display());
    }
    Ok(())
}

#[cfg_attr(windows, allow(dead_code))]
fn macos_info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Tea</string>
  <key>CFBundleDisplayName</key><string>Tea</string>
  <key>CFBundleIdentifier</key><string>dev.tea.harness</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleExecutable</key><string>tea-native</string>
  <key>CFBundleIconFile</key><string>Tea</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
"#
    )
}

#[cfg(not(windows))]
fn package_macos(root: &Path, release_dir: &Path, stage_parent: &Path, bins: &[(PathBuf, &str)], arch: &str) -> Result<(), String> {
    let version = VERSION;
    let app = stage_parent.join("Tea.app");
    let macos_dir = app.join("Contents/MacOS");
    let resources = app.join("Contents/Resources");
    std::fs::create_dir_all(&macos_dir).map_err(|e| format!("create {}: {e}", macos_dir.display()))?;
    std::fs::create_dir_all(&resources).map_err(|e| format!("create {}: {e}", resources.display()))?;
    for (src, name) in bins {
        copy_into(src, &macos_dir.join(name))?;
    }
    std::fs::write(app.join("Contents/Info.plist"), macos_info_plist(version)).map_err(|e| e.to_string())?;
    copy_into(&root.join("LICENSE"), &resources.join("LICENSE.txt"))?;
    let icon_src = root.join("crates/tea-native/icons/icon.png");
    let _ = std::fs::copy(&icon_src, resources.join("tea.png"));

    // Best-effort .icns generation from the 256px app icon (sips + iconutil ship with macOS).
    let iconset = stage_parent.join("Tea.iconset");
    let _ = std::fs::remove_dir_all(&iconset);
    let mut iconset_ok = std::fs::create_dir_all(&iconset).is_ok();
    for (name, size) in [
        ("icon_16x16.png", 16),
        ("icon_16x16@2x.png", 32),
        ("icon_32x32.png", 32),
        ("icon_32x32@2x.png", 64),
        ("icon_128x128.png", 128),
        ("icon_128x128@2x.png", 256),
        ("icon_256x256.png", 256),
        ("icon_256x256@2x.png", 512),
        ("icon_512x512.png", 512),
        ("icon_512x512@2x.png", 1024),
    ] {
        let out = iconset.join(name);
        let px = size.to_string();
        let res = run_tool("sips", &["-z", &px, &px, &icon_src.to_string_lossy(), "--out", &out.to_string_lossy()], stage_parent);
        if res.is_err() {
            iconset_ok = false;
            break;
        }
    }
    if iconset_ok {
        let icns = resources.join("Tea.icns");
        match run_tool("iconutil", &["-c", "icns", &iconset.to_string_lossy(), "-o", &icns.to_string_lossy()], stage_parent) {
            Ok(()) => {}
            Err(e) => println!("note: iconutil failed; using generic app icon: {e}"),
        }
    } else {
        println!("note: sips unavailable; using generic app icon");
    }
    let _ = std::fs::remove_dir_all(&iconset);

    // Ad-hoc signature: required for arm64 and avoids the "damaged" prompt on Apple Silicon.
    step("codesign --force --deep --sign - Tea.app (ad-hoc)");
    if let Err(e) = run_tool("codesign", &["--force", "--deep", "--sign", "-", "Tea.app"], stage_parent) {
        println!("note: ad-hoc codesign skipped: {e}");
    }

    let mut artifacts: Vec<PathBuf> = Vec::new();
    let tar_out = release_dir.join(format!("Tea_{version}_macos_{arch}.tar.gz"));
    let _ = std::fs::remove_file(&tar_out);
    step(&format!("tar {}", tar_out.display()));
    match run_tool("tar", &["-czf", &tar_out.to_string_lossy(), "-C", &stage_parent.to_string_lossy(), "Tea.app"], root) {
        Ok(()) => artifacts.push(tar_out),
        Err(e) => println!("note: macOS tar.gz skipped: {e}"),
    }

    let dmg_out = release_dir.join(format!("Tea_{version}_macos_{arch}.dmg"));
    let _ = std::fs::remove_file(&dmg_out);
    let dmg_src = stage_parent.join("dmg");
    let _ = std::fs::remove_dir_all(&dmg_src);
    let mut dmg_ready = std::fs::create_dir_all(&dmg_src).is_ok();
    if dmg_ready {
        let cp_ok = run_tool("cp", &["-R", "Tea.app", &dmg_src.join("Tea.app").to_string_lossy()], stage_parent).is_ok();
        #[cfg(unix)]
        let link_ok = std::os::unix::fs::symlink("/Applications", dmg_src.join("Applications")).is_ok();
        #[cfg(not(unix))]
        let link_ok = false;
        dmg_ready = cp_ok && link_ok;
    }
    if dmg_ready {
        step(&format!("hdiutil create {}", dmg_out.display()));
        let volname = format!("Tea {version}");
        let args = ["create", "-volname", volname.as_str(), "-srcfolder", &dmg_src.to_string_lossy(), "-ov", "-format", "UDZO", &dmg_out.to_string_lossy()];
        match run_tool("hdiutil", &args, root) {
            Ok(()) if dmg_out.is_file() => artifacts.push(dmg_out),
            Ok(()) => println!("note: hdiutil produced no .dmg; relying on tar.gz"),
            Err(e) => println!("note: hdiutil failed; relying on tar.gz: {e}"),
        }
    } else {
        println!("note: could not stage .dmg contents; relying on tar.gz");
    }
    if artifacts.is_empty() {
        return Err("no macOS package could be produced".to_string());
    }
    write_platform_manifest(release_dir, "macos", arch, &artifacts)?;
    for path in &artifacts {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        println!("package: {} ({size} bytes)", path.display());
    }
    Ok(())
}

/// Asset files in `release/` that `release-upload` publishes to the GitHub Release.
fn uploadable_assets(release_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(release_dir) else { return files };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let package = (name.starts_with("Tea_") && [".exe", ".tar.gz", ".dmg", ".deb", ".zip", ".msi"].iter().any(|ext| name.ends_with(ext)))
            || name.starts_with("SHA256SUMS")
            || name.starts_with("BUILD-INFO")
            || matches!(name.as_str(), "te-x86_64-pc-windows-gnu.exe" | "tea-native-x86_64-pc-windows-gnu.exe" | "tea-mcp-bridge-x86_64-pc-windows-gnu.exe");
        if package {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// Attach every generated package/checksum/manifest in `release/` to an existing GitHub
/// Release using the runner's authenticated `gh` CLI (`GH_TOKEN` is set by Actions).
pub(crate) fn release_upload(tag: &str) -> Result<(), String> {
    let tag = tag.trim();
    if tag.is_empty() || tag.starts_with('-') {
        return Err(format!("invalid release tag: {tag:?}"));
    }
    let release_dir = repo_root().join("release");
    let files = uploadable_assets(&release_dir);
    if files.is_empty() {
        return Err(format!("no release assets found in {}", release_dir.display()));
    }
    let gh = std::env::var("GH_BIN").unwrap_or_else(|_| "gh".to_string());
    // Make tag-triggered runs work too: create the release if this tag has none yet.
    let exists = Command::new(&gh)
        .args(["release", "view", tag, "--json", "tagName"])
        .current_dir(repo_root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !exists {
        let title = format!("Tea {tag}");
        let created = Command::new(&gh)
            .args(["release", "create", tag, "--title", &title, "--generate-notes"])
            .current_dir(repo_root())
            .output()
            .map_err(|e| format!("failed to run {gh} release create: {e}"))?;
        if !created.status.success() {
            return Err(format!("gh release create {tag} failed: {}", tail(&String::from_utf8_lossy(&created.stderr), 1200).trim()));
        }
    }
    // `gh release upload --clobber` can still race a previous run's asset (HTTP 422
    // "ReleaseAsset.name already exists"), so delete each name explicitly first and retry
    // the upload once or twice if GitHub still reports a conflict.
    let delete_existing = |files: &[PathBuf]| {
        for f in files {
            if let Some(name) = f.file_name().and_then(|n| n.to_str()) {
                let _ = Command::new(&gh)
                    .args(["release", "delete-asset", tag, name, "--yes"])
                    .current_dir(repo_root())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    };
    let mut last_err = String::new();
    for attempt in 1..=3 {
        delete_existing(&files);
        let mut cmd = Command::new(&gh);
        cmd.arg("release").arg("upload").arg(tag);
        for f in &files {
            cmd.arg(f);
        }
        cmd.arg("--clobber");
        cmd.current_dir(repo_root());
        let out = cmd.output().map_err(|e| format!("failed to run {gh}: {e}"))?;
        if out.status.success() {
            println!("release-upload: attached {} asset(s) to release {tag}", files.len());
            for f in &files {
                if let Some(name) = f.file_name().and_then(|n| n.to_str()) {
                    println!("  {name}");
                }
            }
            return Ok(());
        }
        last_err = format!(
            "gh release upload failed ({}): {}{}",
            out.status,
            tail(&String::from_utf8_lossy(&out.stderr), 2000).trim(),
            tail(&String::from_utf8_lossy(&out.stdout), 800).trim()
        );
        if attempt < 3 {
            eprintln!("release-upload attempt {attempt}/3 failed: {last_err}; retrying in 3s");
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
    }
    Err(last_err)
}

/// `cargo metadata`-free smoke helper kept testable: package asset stem for a target.
#[allow(dead_code)]
fn asset_stem(platform: &str, arch: &str) -> String {
    format!("Tea_{VERSION}_{platform}_{arch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_keys_match_release_naming() {
        assert!(matches!(arch_key(), "x64" | "arm64"));
        assert!(matches!(deb_arch(), "amd64" | "arm64" | "armhf"));
        assert!(matches!(platform_key(), "linux" | "macos" | "unix"));
        let _ = asset_stem("linux", "x64");
    }

    #[test]
    fn uploadable_assets_filters_build_noise() {
        let dir = std::env::temp_dir().join(format!(
            "tea_xtask_assets_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "Tea_0.1.0_linux_x64.tar.gz",
            "Tea_0.1.0_macos_arm64.dmg",
            "Tea_0.1.0_x64-setup.exe",
            "SHA256SUMS-linux-x64.txt",
            "BUILD-INFO-macos-arm64.json",
            "te-x86_64-pc-windows-gnu.exe",
            "stage",
            "notes.txt",
        ] {
            let p = dir.join(name);
            if name.ends_with(".exe") || name.contains('.') {
                std::fs::write(&p, b"x").unwrap();
            } else {
                std::fs::create_dir_all(&p).unwrap();
            }
        }
        let names: Vec<String> = uploadable_assets(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert!(names.contains(&"Tea_0.1.0_linux_x64.tar.gz".to_string()));
        assert!(names.contains(&"Tea_0.1.0_macos_arm64.dmg".to_string()));
        assert!(names.contains(&"Tea_0.1.0_x64-setup.exe".to_string()));
        assert!(names.contains(&"SHA256SUMS-linux-x64.txt".to_string()));
        assert!(names.contains(&"BUILD-INFO-macos-arm64.json".to_string()));
        assert!(!names.contains(&"notes.txt".to_string()));
        assert!(!names.iter().any(|n| n == "stage"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn macos_info_plist_has_required_keys() {
        let plist = macos_info_plist("9.9.9");
        for needle in ["CFBundleExecutable", "tea-native", "CFBundleIdentifier", "dev.tea.harness", "9.9.9", "APPL"] {
            assert!(plist.contains(needle), "plist missing {needle}");
        }
    }
}
