//! Property tests for xtask helpers (BUG-111 / BUG-112).
//!
//! * BUG-111: the NSIS template must remove the legacy Tauri binary/shortcuts and point
//!   every new shortcut at `tea-native.exe` with `tea.ico` (property over the template
//!   with generated substitutions; an actual installer run is still a release-time check).
//! * BUG-112: `repo_root()` used to be the compile-time `CARGO_MANIFEST_DIR`, so a cached
//!   xtask in a shared target dir operated on a stale checkout. It must follow the
//!   current working directory when that is a Tea checkout.

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// RAII temp directory (pid + nanos + counter, removed on drop).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_xtask_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Compile-time repository root of the checkout this test binary was built from.
fn crate_manifest_repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("crates/tea-xtask lives in the repo").to_path_buf()
}

/// Replica of the substitution `package_installer` applies to [`NSIS_TEMPLATE`].
fn render_nsis(version: &str, stage: &str, out_file: &str) -> String {
    NSIS_TEMPLATE
        .replace("{VERSION}", version)
        .replace("{SRCDIR}", stage)
        .replace("{ICON}", &format!("{stage}\\tea.ico"))
        .replace("{HEADER_BMP}", &format!("{stage}\\installer-header.bmp"))
        .replace("{WELCOME_BMP}", &format!("{stage}\\installer-welcome.bmp"))
        .replace("{LICENSE_PAGE}", &format!("{stage}\\installer-license.txt"))
        .replace("{OUTFILE}", out_file)
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-111: after substituting arbitrary version / staging paths, the generated NSIS
    /// script removes every legacy Tauri file (before creating shortcuts), recreates the
    /// desktop and Start Menu shortcuts against `tea-native.exe` with `tea.ico`, records
    /// `MainBinaryName=tea-native.exe`, and removes the shortcuts + legacy files on
    /// uninstall.
    #[test]
    fn prop_bug_111_installer_script_targets_native_binary_and_cleans_legacy(
        version in "[0-9]{1,2}\\.[0-9]{1,3}\\.[0-9]{1,3}",
        stage in "[A-Za-z0-9 _-]{3,28}",
        out_name in "[A-Za-z0-9 _-]{3,28}",
    ) {
        let out_file = format!("{stage}/{out_name}.exe");
        let script = render_nsis(&version, &stage, &out_file);
        for placeholder in ["{VERSION}", "{SRCDIR}", "{ICON}", "{HEADER_BMP}", "{WELCOME_BMP}", "{LICENSE_PAGE}", "{OUTFILE}"] {
            prop_assert!(!script.contains(placeholder), "placeholder {placeholder} left unreplaced");
        }
        // License page: shown right after Welcome and before Directory; the mandatory
        // "I agree" checkbox (MUI_LICENSEPAGE_CHECKBOX → LicenseForceSelection checkbox)
        // keeps Next disabled until the user accepts, so installing requires agreement.
        let welcome_at = script.find("!insertmacro MUI_PAGE_WELCOME").expect("welcome page");
        let license_at = script.find("!insertmacro MUI_PAGE_LICENSE").expect("license page");
        let directory_at = script.find("!insertmacro MUI_PAGE_DIRECTORY").expect("directory page");
        prop_assert!(welcome_at < license_at && license_at < directory_at, "license page must sit between Welcome and Directory");
        prop_assert!(script.contains(&format!("!insertmacro MUI_PAGE_LICENSE \"{stage}\\installer-license.txt\"")), "license page uses the staged agreement text");
        let checkbox_at = script.find("!define MUI_LICENSEPAGE_CHECKBOX").expect("license checkbox force-selection");
        prop_assert!(checkbox_at < license_at, "MUI_LICENSEPAGE_CHECKBOX must be defined before the license page macro consumes it");
        prop_assert!(script.contains("!define MUI_LICENSEPAGE_CHECKBOX_TEXT \"$(TeaLicenseCheckbox)\""));
        prop_assert!(script.contains("LangString TeaLicenseCheckbox 2052"));
        prop_assert!(script.contains("LangString TeaLicenseCheckbox 1033"));
        prop_assert!(script.contains(&format!("VIProductVersion \"{version}.0\"")), "version is substituted");
        prop_assert!(script.contains(&format!("OutFile \"{out_file}\"")), "output file is substituted");
        prop_assert!(script.contains(&format!("File \"{stage}\\tea-native.exe\"")), "stages the native binary");
        prop_assert!(script.contains(&format!("File \"{stage}\\te.exe\"")), "stages the CLI");
        prop_assert!(script.contains(&format!("File \"/oname=tea.ico\" \"{stage}\\tea.ico\"")), "stages tea.ico");
        prop_assert!(script.contains("WriteRegStr HKCU \"${UNINST_KEY}\" \"MainBinaryName\" \"tea-native.exe\""), "ARIA app path resolves to tea-native.exe");
        prop_assert!(script.contains("!define MUI_FINISHPAGE_RUN \"$INSTDIR\\tea-native.exe\""), "Finish page runs the native app");

        // Every CreateShortcut targets the native app (or the uninstaller) with tea.ico,
        // never the removed `tea-desktop.exe`.
        let shortcuts: Vec<&str> = script.lines().filter(|l| l.trim_start().starts_with("CreateShortcut ")).collect();
        prop_assert_eq!(shortcuts.len(), 3, "desktop shortcut + Start Menu app + Start Menu uninstall");
        for line in &shortcuts {
            prop_assert!(!line.contains("tea-desktop"), "shortcut must not point at the legacy binary: {line}");
            prop_assert!(line.contains("$INSTDIR\\tea.ico"), "shortcut uses the green Tea icon: {line}");
            prop_assert!(line.contains("$INSTDIR\\tea-native.exe") || line.contains("$INSTDIR\\uninstall.exe"), "{line}");
        }
        prop_assert!(shortcuts.iter().any(|l| l.contains("\"$DESKTOP\\Tea.lnk\"") && l.contains("\"$INSTDIR\\tea-native.exe\"")));
        prop_assert!(shortcuts.iter().any(|l| l.contains("\"$SMPROGRAMS\\Tea\\Tea.lnk\"") && l.contains("\"$INSTDIR\\tea-native.exe\"")));

        // Legacy cleanup happens before the shortcuts are created so an upgrade over a
        // Tauri install replaces them; the legacy banner/Start Menu link are removed too.
        let first_shortcut = script.find("CreateShortcut ").expect("has shortcuts");
        for legacy in [
            "Delete \"$INSTDIR\\tea-desktop.exe\"",
            "Delete \"$INSTDIR\\WebView2Loader.dll\"",
            "Delete \"$SMPROGRAMS\\Tea.lnk\"",
        ] {
            let at = script.find(legacy).unwrap_or_else(|| panic!("template must contain `{legacy}`"));
            prop_assert!(at < first_shortcut, "`{legacy}` must run before shortcuts are created");
        }

        // Uninstall removes every shortcut and both old and new binaries.
        let uninstall_at = script.find("Section \"Uninstall\"").expect("uninstall section");
        let uninstall = &script[uninstall_at..];
        for needed in [
            "Delete \"$DESKTOP\\Tea.lnk\"",
            "Delete \"$SMPROGRAMS\\Tea\\Tea.lnk\"",
            "Delete \"$SMPROGRAMS\\Tea.lnk\"",
            "Delete \"$SMPROGRAMS\\Tea\\Uninstall.lnk\"",
            "RMDir \"$SMPROGRAMS\\Tea\"",
            "Delete \"$INSTDIR\\tea-native.exe\"",
            "Delete \"$INSTDIR\\tea-desktop.exe\"",
            "Delete \"$INSTDIR\\WebView2Loader.dll\"",
            "DeleteRegKey HKCU \"${UNINST_KEY}\"",
        ] {
            prop_assert!(uninstall.contains(needed), "uninstall section must contain `{needed}`");
        }
        prop_assert!(!uninstall.contains("CreateShortcut"), "uninstall never creates shortcuts");
    }

    /// BUG-112: `repo_root_for` returns the checkout the command is run from when the cwd
    /// contains `Cargo.toml` + `crates/tea-xtask` (never a compile-time snapshot baked into
    /// a shared target dir), and otherwise falls back to the repository containing the
    /// xtask crate. The result is always a real Tea checkout and is idempotent.
    /// Uses the pure `repo_root_for(Some(cwd))` helper instead of mutating the process cwd,
    /// so parallel tests in this binary that call `repo_root()` never observe a fake cwd.
    #[test]
    fn prop_bug_112_repo_root_follows_cwd_checkout(
        checkout_name in "[A-Za-z][A-Za-z0-9_-]{0,15}",
        extra_crate in "[a-z][a-z0-9_]{0,10}",
        make_checkout in any::<bool>(),
    ) {
        let tmp = TempDir::new("repo_root");

        let target = if make_checkout {
            let root = tmp.path().join(&checkout_name);
            std::fs::create_dir_all(root.join("crates").join("tea-xtask")).unwrap();
            std::fs::create_dir_all(root.join("crates").join(&extra_crate)).unwrap();
            std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/tea-xtask\"]\n").unwrap();
            root
        } else {
            // An unrelated directory that is not a Tea checkout: must fall back to the
            // manifest-derived repository, never to the fake directory.
            let other = tmp.path().join(format!("other_{checkout_name}")).join(&extra_crate);
            std::fs::create_dir_all(&other).unwrap();
            other
        };

        let got = repo_root_for(Some(&target));
        let expected = if make_checkout { target.clone() } else { crate_manifest_repo_root() };
        prop_assert_eq!(got.canonicalize().unwrap(), expected.canonicalize().unwrap());
        if make_checkout {
            prop_assert_ne!(got.canonicalize().unwrap(), crate_manifest_repo_root().canonicalize().unwrap(), "must not be the compile-time checkout");
        }
        prop_assert!(repo_root_for(Some(&target)) == got, "repo_root is deterministic");
        prop_assert!(got.join("Cargo.toml").is_file(), "resolved root is a Cargo workspace: {}", got.display());
        prop_assert!(got.join("crates").join("tea-xtask").is_dir(), "resolved root contains the xtask crate: {}", got.display());
    }
}

/// A sanity companion for BUG-112 without generated inputs: the current repo's own root
/// resolves to a directory containing `crates/tea-xtask/Cargo.toml`.
#[test]
fn prop_bug_112_repo_root_default_is_a_tea_checkout() {
    let root = repo_root();
    assert!(root.join("Cargo.toml").is_file(), "{}", root.display());
    assert!(root.join("crates").join("tea-xtask").join("Cargo.toml").is_file(), "{}", root.display());
}
