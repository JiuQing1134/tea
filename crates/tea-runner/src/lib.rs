//! Language project detection and verification plans (Phase 0/2).
//!
//! External toolchains only: the harness never bundles compilers or language
//! runtimes. Missing toolchains surface as verify failures with a clear
//! message rather than silent success.

pub mod env;
pub mod launch;

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectKind {
    Rust,
    Python,
    Cpp,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyKind {
    Build,
    Test,
    Lint,
    Format,
    Office,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyCommand {
    pub name: String,
    pub kind: VerifyKind,
    pub program: String,
    pub args: Vec<String>,
}

impl VerifyCommand {
    pub fn display(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyPlan {
    pub language: String,
    pub commands: Vec<VerifyCommand>,
    pub notes: Vec<String>,
}

impl VerifyPlan {
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

fn cmd(name: &str, kind: VerifyKind, program: &str, args: &[&str]) -> VerifyCommand {
    VerifyCommand { name: name.to_string(), kind, program: program.to_string(), args: args.iter().map(|s| s.to_string()).collect() }
}

pub fn detect_project(root: &Path) -> ProjectKind {
    if root.join("Cargo.toml").is_file() {
        return ProjectKind::Rust;
    }
    if ["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", "pytest.ini"].iter().any(|f| root.join(f).is_file()) {
        return ProjectKind::Python;
    }
    if ["CMakeLists.txt", "Makefile", "makefile", "compile_commands.json", "meson.build"].iter().any(|f| root.join(f).is_file()) {
        return ProjectKind::Cpp;
    }
    ProjectKind::Unknown
}

fn python_executable(root: &Path) -> String {
    let candidates = [".venv/Scripts/python.exe", ".venv/bin/python", ".venv/bin/python3", "venv/Scripts/python.exe", "venv/bin/python", "venv/bin/python3"];
    for rel in candidates {
        let p = root.join(rel);
        if p.is_file() {
            return p.to_string_lossy().replace('\\', "/");
        }
    }
    if cfg!(windows) {
        "python".to_string()
    } else {
        "python3".to_string()
    }
}

/// The ASCII characters of a project file, which hold all that is looked for.
/// Windows PowerShell writes UTF-16 (`pip freeze > requirements.txt`), and the
/// comments may be in GBK.
fn ascii_text(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    bytes.into_iter().filter(|b| matches!(b, 1..=127)).map(char::from).collect()
}

fn py_uses_pytest(root: &Path) -> bool {
    root.join("pytest.ini").is_file()
        || ["pyproject.toml", "setup.cfg"].iter().any(|file| ascii_text(&root.join(file)).contains("pytest"))
        || ascii_text(&root.join("requirements.txt")).lines().any(|line| {
            let package = line.trim_start().split([' ', '\t', '[', '<', '>', '=', '!', '~', ';', '@', '#']).next().unwrap_or_default();
            package.eq_ignore_ascii_case("pytest")
        })
        || root.join("tests").is_dir()
}

fn cpp_plan(root: &Path) -> VerifyPlan {
    let mut commands = Vec::new();
    let mut notes = Vec::new();
    let cmake = root.join("CMakeLists.txt").is_file();
    if cmake {
        let build_dir = "build";
        let cache = root.join(build_dir).join("CMakeCache.txt");
        if !cache.is_file() {
            commands.push(cmd("configure", VerifyKind::Build, "cmake", &["-S", ".", "-B", build_dir]));
        }
        commands.push(cmd("build", VerifyKind::Build, "cmake", &["--build", build_dir]));
        let ctest_file = root.join(build_dir).join("CTestTestfile.cmake");
        let lists = ascii_text(&root.join("CMakeLists.txt"));
        if ctest_file.is_file() || lists.contains("enable_testing") || lists.contains("CTest") {
            commands.push(cmd("test", VerifyKind::Test, "ctest", &["--test-dir", build_dir, "--output-on-failure"]));
        } else {
            notes.push("CMake project has no tests configured (ctest skipped)".into());
        }
        return VerifyPlan { language: "cpp".into(), commands, notes };
    }
    if root.join("Makefile").is_file() || root.join("makefile").is_file() {
        commands.push(cmd("build", VerifyKind::Build, "make", &[]));
        notes.push("Makefile project: no test target auto-detected; configure [verify] for tests".into());
        return VerifyPlan { language: "cpp".into(), commands, notes };
    }
    notes.push("C/C++ files detected but no CMakeLists.txt/Makefile found".into());
    VerifyPlan { language: "cpp".into(), commands, notes }
}

/// Build the default verification plan for `root` (pure, no execution).
pub fn detect_verify_plan(root: &Path) -> VerifyPlan {
    match detect_project(root) {
        ProjectKind::Rust => {
            let commands = vec![
                cmd("check", VerifyKind::Build, "cargo", &["check", "--workspace", "--all-targets"]),
                cmd("test", VerifyKind::Test, "cargo", &["test", "--workspace"]),
            ];
            let mut notes = Vec::new();
            if root.join("rust-toolchain.toml").is_file() || root.join("rust-toolchain").is_file() {
                notes.push("rust-toolchain file present: cargo selects the pinned toolchain".into());
            }
            VerifyPlan { language: "rust".into(), commands, notes }
        }
        ProjectKind::Python => {
            let py = python_executable(root);
            let mut commands = Vec::new();
            let mut notes = Vec::new();
            if py_uses_pytest(root) {
                commands.push(cmd("pytest", VerifyKind::Test, &py, &["-m", "pytest", "-q"]));
            } else {
                commands.push(cmd("unittest", VerifyKind::Test, &py, &["-m", "unittest", "discover", "-v"]));
                notes.push("no pytest config detected; using unittest discover".into());
            }
            if py == "python" || py == "python3" {
                notes.push("no project venv detected; using global interpreter".into());
            }
            VerifyPlan { language: "python".into(), commands, notes }
        }
        ProjectKind::Cpp => cpp_plan(root),
        ProjectKind::Unknown => VerifyPlan {
            language: "unknown".into(),
            commands: Vec::new(),
            notes: vec!["no project detected (Cargo.toml / pyproject.toml / CMakeLists.txt / Makefile)".into()],
        },
    }
}

/// Convenience for callers that need an absolute build root.
pub fn canonical_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// Locate an executable on PATH (adds `.exe` on Windows). No shell involved.
pub fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let mut names = Vec::new();
    let lower = bin.to_ascii_lowercase();
    let has_ext = lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".com");
    if cfg!(windows) {
        if has_ext {
            names.push(bin.to_string());
        } else {
            // PATHEXT order on Windows: prefer real executables, then shims
            // installed by npm (`*.cmd`) so tools like pyright-langserver are
            // found instead of a non-executable extensionless shell script.
            names.push(format!("{bin}.exe"));
            names.push(format!("{bin}.com"));
            names.push(format!("{bin}.cmd"));
            names.push(format!("{bin}.bat"));
            names.push(bin.to_string());
        }
    } else {
        names.push(bin.to_string());
    }
    for dir in std::env::split_paths(&path) {
        for name in &names {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_runner_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_rust_plan() {
        let dir = tmp("rust");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        assert_eq!(detect_project(&dir), ProjectKind::Rust);
        let plan = detect_verify_plan(&dir);
        assert_eq!(plan.language, "rust");
        assert_eq!(plan.commands.len(), 2);
        assert_eq!(plan.commands[0].program, "cargo");
        assert!(plan.commands[0].args.contains(&"check".to_string()));
        assert!(plan.commands[1].args.contains(&"test".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_python_plan_with_venv_and_pytest() {
        let dir = tmp("python");
        std::fs::write(dir.join("pyproject.toml"), "[tool.pytest.ini_options]\n").unwrap();
        std::fs::create_dir_all(dir.join(".venv/Scripts")).unwrap();
        std::fs::write(dir.join(".venv/Scripts/python.exe"), "").unwrap();
        assert_eq!(detect_project(&dir), ProjectKind::Python);
        let plan = detect_verify_plan(&dir);
        assert_eq!(plan.language, "python");
        assert_eq!(plan.commands.len(), 1);
        if cfg!(windows) {
            assert!(plan.commands[0].program.contains(".venv/Scripts/python.exe"));
        }
        assert!(plan.commands[0].args.contains(&"pytest".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn requirements_select_pytest_only_for_the_package_itself() {
        let dir = tmp("requirements");
        let path = dir.join("requirements.txt");
        for (requirements, command) in [("# pytest\npytest-helper", "unittest"), ("Pytest>=7.4", "pytest"), ("pytest", "pytest")] {
            std::fs::write(&path, requirements).unwrap();
            assert_eq!(detect_verify_plan(&dir).commands[0].name, command);
        }
        let utf16: Vec<u8> = "\u{feff}pytest==7.4\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for requirements in [utf16, b"# \xB2\xE2\xCA\xD4\npytest\n".to_vec()] {
            std::fs::write(&path, &requirements).unwrap();
            assert_eq!(detect_verify_plan(&dir).commands[0].name, "pytest", "{requirements:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detects_cpp_cmake_plan_with_and_without_configure() {
        let dir = tmp("cpp");
        std::fs::write(dir.join("CMakeLists.txt"), "cmake_minimum_required(VERSION 3.10)\nenable_testing()\nadd_test(t c)\n").unwrap();
        assert_eq!(detect_project(&dir), ProjectKind::Cpp);
        let plan = detect_verify_plan(&dir);
        assert_eq!(plan.language, "cpp");
        assert_eq!(plan.commands.len(), 3);
        assert_eq!(plan.commands[0].name, "configure");
        assert_eq!(plan.commands[1].name, "build");
        assert_eq!(plan.commands[2].name, "test");
        // With an existing build cache the configure step disappears.
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(dir.join("build/CMakeCache.txt"), "").unwrap();
        let plan2 = detect_verify_plan(&dir);
        assert!(!plan2.commands.iter().any(|c| c.name == "configure"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_project_is_empty() {
        let dir = tmp("unknown");
        assert_eq!(detect_project(&dir), ProjectKind::Unknown);
        assert!(detect_verify_plan(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
