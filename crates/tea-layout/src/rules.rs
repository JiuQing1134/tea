//! Convention model: built-in language profiles, `.tea/layout.toml` parsing
//! and resolution into [`LayoutRules`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Enforcement mode for the layout convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    /// No prompt section, no checks, no events.
    Off,
    /// Check and report (`layout/violation` event + note in the tool result), never block.
    Warn,
    /// Reject misplaced / misnamed new files with an exact suggested path.
    Enforce,
    /// Rewrite the target path to the suggested one automatically (best for weak models).
    Fix,
}

impl LayoutMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "none" => Ok(LayoutMode::Off),
            "warn" | "warning" => Ok(LayoutMode::Warn),
            "enforce" | "strict" => Ok(LayoutMode::Enforce),
            "fix" | "auto" => Ok(LayoutMode::Fix),
            other => Err(format!("unknown layout mode `{other}` (use off | warn | enforce | fix)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LayoutMode::Off => "off",
            LayoutMode::Warn => "warn",
            LayoutMode::Enforce => "enforce",
            LayoutMode::Fix => "fix",
        }
    }

    pub fn is_active(self) -> bool {
        !matches!(self, LayoutMode::Off)
    }
}

/// Free-function alias used by CLI/RPC flag parsing.
pub fn parse_mode(s: &str) -> Result<LayoutMode, String> {
    LayoutMode::parse(s)
}

/// One built-in language profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProfileKind {
    Rust,
    Python,
    Js,
    Go,
    C,
    Cpp,
}

impl ProfileKind {
    pub fn label(self) -> &'static str {
        match self {
            ProfileKind::Rust => "rust",
            ProfileKind::Python => "python",
            ProfileKind::Js => "typescript/javascript",
            ProfileKind::Go => "go",
            ProfileKind::C => "c",
            ProfileKind::Cpp => "c/c++",
        }
    }
}

/// Static profile table. All names are lower-case ASCII; root file entries are
/// glob patterns matched against a top-level file name.
#[derive(Debug, Clone, Copy)]
pub struct ProfileInfo {
    pub kind: ProfileKind,
    pub label: &'static str,
    pub manifests: &'static [&'static str],
    pub code_exts: &'static [&'static str],
    pub root_files: &'static [&'static str],
    pub dirs: &'static [&'static str],
    pub test_style: TestStyle,
    pub src_case: &'static [crate::naming::Case],
    pub dir_case: &'static [crate::naming::Case],
    pub entry_names: &'static [&'static str],
}

/// How a language names test files. `{{name}}` is the module stem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestStyle {
    /// `tests/<name>_test.rs` (also accepts any snake_case `.rs` inside `tests/`)
    Rust,
    /// `tests/test_<name>.py`
    Python,
    /// `tests/<name>.test.ts` or `<name>.spec.ts` (also allowed next to the module)
    Js,
    /// `<name>_test.go` (colocated)
    Go,
    /// `tests/<name>_test.c/.cpp`
    C,
    /// Generic: any lower-case name inside the tests dir.
    Any,
}

use crate::naming::Case;

const PROFILE_TABLE: &[ProfileInfo] = &[
    ProfileInfo {
        kind: ProfileKind::Rust,
        label: "rust",
        manifests: &["Cargo.toml"],
        code_exts: &["rs"],
        root_files: &[
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "rust-toolchain.toml",
            "rust-toolchain",
            "rustfmt.toml",
            ".rustfmt.toml",
            "clippy.toml",
            ".clippy.toml",
            "deny.toml",
            "Cross.toml",
            "rust-toolchain.*",
        ],
        dirs: &["crates", "xtask", "fuzz", "migrations"],
        test_style: TestStyle::Rust,
        src_case: &[Case::Snake],
        dir_case: &[Case::Snake],
        entry_names: &["main", "lib", "mod", "build"],
    },
    ProfileInfo {
        kind: ProfileKind::Python,
        label: "python",
        manifests: &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt"],
        code_exts: &["py", "pyi"],
        root_files: &[
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "pytest.ini",
            "tox.ini",
            ".python-version",
            ".coveragerc",
            "Pipfile",
            "Pipfile.lock",
            "poetry.lock",
            "uv.lock",
            "environment.yml",
            "noxfile.py",
            "requirements*.txt",
        ],
        dirs: &["notebooks"],
        test_style: TestStyle::Python,
        src_case: &[Case::Snake],
        dir_case: &[Case::Snake],
        entry_names: &["main", "__init__", "__main__", "conftest", "setup"],
    },
    ProfileInfo {
        kind: ProfileKind::Js,
        label: "typescript/javascript",
        manifests: &["package.json", "tsconfig.json"],
        code_exts: &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"],
        root_files: &[
            "package.json",
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "bun.lockb",
            "bun.lock",
            "tsconfig*.json",
            "jsconfig.json",
            "deno.json",
            "deno.jsonc",
            "biome.json",
            "*.config.*",
            ".eslintrc*",
            ".prettierrc*",
            ".babelrc*",
            ".npmrc",
            ".nvmrc",
            ".node-version",
            ".browserslistrc",
            "index.html",
            "next-env.d.ts",
        ],
        dirs: &["public", "static", "packages", "apps", "lib", "e2e", "stories"],
        test_style: TestStyle::Js,
        src_case: &[Case::Kebab, Case::Camel],
        dir_case: &[Case::Kebab, Case::Camel],
        entry_names: &["main", "index", "app", "server", "cli"],
    },
    ProfileInfo {
        kind: ProfileKind::Go,
        label: "go",
        manifests: &["go.mod"],
        code_exts: &["go"],
        root_files: &["go.mod", "go.sum", "go.work", "go.work.sum"],
        dirs: &["cmd", "internal", "pkg", "api", "deployments", "deploy", "test"],
        test_style: TestStyle::Go,
        src_case: &[Case::Snake],
        dir_case: &[Case::Snake],
        entry_names: &["main", "doc"],
    },
    ProfileInfo {
        kind: ProfileKind::C,
        label: "c",
        manifests: &["CMakeLists.txt", "meson.build"],
        code_exts: &["c", "h"],
        root_files: &["CMakeLists.txt", "meson.build", ".clang-format", ".clang-tidy", "CMakePresets.json", "*.cmake"],
        dirs: &["include", "lib", "third_party", "cmake", "benchmarks", "deps"],
        test_style: TestStyle::C,
        src_case: &[Case::Snake],
        dir_case: &[Case::Snake],
        entry_names: &["main"],
    },
    ProfileInfo {
        kind: ProfileKind::Cpp,
        label: "c/c++",
        manifests: &["CMakeLists.txt", "meson.build"],
        code_exts: &["c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "inl"],
        root_files: &["CMakeLists.txt", "meson.build", ".clang-format", ".clang-tidy", "CMakePresets.json", "*.cmake"],
        dirs: &["include", "lib", "third_party", "cmake", "benchmarks", "deps"],
        test_style: TestStyle::C,
        src_case: &[Case::Snake],
        dir_case: &[Case::Snake],
        entry_names: &["main"],
    },
];

pub fn profile_info(kind: ProfileKind) -> &'static ProfileInfo {
    PROFILE_TABLE.iter().find(|p| p.kind == kind).expect("every ProfileKind has a table entry")
}

/// Root files allowed in every project (glob patterns against the file name).
pub const COMMON_ROOT_FILES: &[&str] = &[
    "README*",
    "LICENSE*",
    "LICENCE*",
    "NOTICE",
    "CHANGELOG*",
    "CONTRIBUTING*",
    "CODE_OF_CONDUCT*",
    "SECURITY*",
    "AUTHORS",
    "AGENTS.md",
    "CLAUDE.md",
    "Makefile",
    "Justfile",
    "Dockerfile",
    "docker-compose*.yml",
    "docker-compose*.yaml",
    ".gitignore",
    ".gitattributes",
    ".gitmodules",
    ".editorconfig",
    ".dockerignore",
    ".env.example",
    ".env.sample",
    ".pre-commit-config.yaml",
];

/// Top-level directories allowed in every project.
pub const COMMON_ROOT_DIRS: &[&str] = &["src", "tests", "docs", "scripts", "examples", "benches", "fixtures", "assets", "config", "data", "resources"];

/// Resolved directory map (relative to the workspace root, forward slashes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirMap {
    pub src: String,
    pub tests: String,
    pub docs: String,
    pub scripts: String,
    pub examples: String,
    pub benches: String,
    pub fixtures: String,
    pub assets: String,
    pub config: String,
    pub data: String,
}

impl Default for DirMap {
    fn default() -> Self {
        Self {
            src: "src".into(),
            tests: "tests".into(),
            docs: "docs".into(),
            scripts: "scripts".into(),
            examples: "examples".into(),
            benches: "benches".into(),
            fixtures: "tests/fixtures".into(),
            assets: "assets".into(),
            config: "config".into(),
            data: "data".into(),
        }
    }
}

impl DirMap {
    pub fn values(&self) -> [&str; 10] {
        [&self.src, &self.tests, &self.docs, &self.scripts, &self.examples, &self.benches, &self.fixtures, &self.assets, &self.config, &self.data]
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LayoutDirsFile {
    #[serde(default)]
    pub src: Option<String>,
    #[serde(default)]
    pub tests: Option<String>,
    #[serde(default)]
    pub docs: Option<String>,
    #[serde(default)]
    pub scripts: Option<String>,
    #[serde(default)]
    pub examples: Option<String>,
    #[serde(default)]
    pub benches: Option<String>,
    #[serde(default)]
    pub fixtures: Option<String>,
    #[serde(default)]
    pub assets: Option<String>,
    #[serde(default)]
    pub config: Option<String>,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LayoutAllowFile {
    #[serde(default)]
    pub root_files: Vec<String>,
    #[serde(default)]
    pub root_dirs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LayoutIgnoreFile {
    #[serde(default)]
    pub paths: Vec<String>,
}

/// Project-level convention file: `<workspace>/.tea/layout.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LayoutFile {
    /// `off | warn | enforce | fix` (unset → user config → `enforce`).
    #[serde(default)]
    pub mode: Option<String>,
    /// `auto | rust | python | typescript | go | c | cpp | generic`.
    #[serde(default)]
    pub language: Option<String>,
    /// Scratch directory (default `.tea/scratch`).
    #[serde(default)]
    pub scratch_dir: Option<String>,
    #[serde(default)]
    pub dirs: LayoutDirsFile,
    #[serde(default)]
    pub allow: LayoutAllowFile,
    #[serde(default)]
    pub ignore: LayoutIgnoreFile,
}

/// Normalize a relative path: forward slashes, no leading `./`, no trailing `/`.
pub fn normalize_rel(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    // Trimming and stripping a trailing `/` can expose more of either
    // ("a /" -> "a ", "// /" -> "//" -> "/"), so iterate to a fixed point to
    // keep the result canonical and idempotent (INV-R-45).
    loop {
        let before = s.len();
        let before_first = s.bytes().next();
        let before_last = s.bytes().last();
        s = s.trim().to_string();
        while let Some(rest) = s.strip_prefix("./") {
            s = rest.to_string();
        }
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        if s.len() == before && s.bytes().next() == before_first && s.bytes().last() == before_last {
            break;
        }
    }
    s.trim().to_string()
}

pub(crate) fn sanitize_rel_dir(value: &str) -> Option<String> {
    let s = normalize_rel(value);
    if s.is_empty() || s.starts_with('/') || s == "." || s == ".." {
        return None;
    }
    if s.split('/').any(|seg| {
        seg.is_empty()
            || seg == ".."
            || seg == "."
            // Windows drive prefixes (`C:` / `D:rel`) and NTFS alternate data
            // streams (`name:stream`); `Path::join` would replace the base
            // directory for a prefixed component, escaping the workspace.
            || seg.contains(':')
            // Windows silently strips trailing dots/spaces from components.
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || seg.contains('\0')
    }) {
        return None;
    }
    Some(s)
}

fn sanitize_glob(value: &str) -> Option<String> {
    let s = value.trim().replace('\\', "/");
    if s.is_empty() || s.contains("..") || s.starts_with('/') {
        return None;
    }
    Some(s)
}

fn sanitize_name(value: &str) -> Option<String> {
    let s = value.trim();
    if s.is_empty() || s.contains('/') || s.contains('\\') || s.contains("..") {
        return None;
    }
    Some(s.to_string())
}

fn forced_profiles(language: &str) -> Result<Vec<ProfileKind>, String> {
    match language.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(Vec::new()),
        "rust" => Ok(vec![ProfileKind::Rust]),
        "python" | "py" => Ok(vec![ProfileKind::Python]),
        "typescript" | "javascript" | "ts" | "js" => Ok(vec![ProfileKind::Js]),
        "go" | "golang" => Ok(vec![ProfileKind::Go]),
        "c" => Ok(vec![ProfileKind::C]),
        "cpp" | "c++" | "cxx" => Ok(vec![ProfileKind::Cpp]),
        "generic" | "none" => Ok(Vec::new()),
        other => Err(format!("unknown layout language `{other}` (use auto | rust | python | typescript | go | c | cpp | generic)")),
    }
}

/// Detect the languages present at the workspace root from manifests (and, for
/// C / C++, root source files). Empty result = generic workspace.
pub fn detect_profiles(root: &Path) -> Vec<ProfileKind> {
    let names: Vec<(String, bool)> = std::fs::read_dir(root)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| (e.file_name().to_string_lossy().to_string(), e.path().is_dir())).collect())
        .unwrap_or_default();
    let has_file = |n: &str| names.iter().any(|(name, is_dir)| !is_dir && name == n);
    let exts: Vec<String> =
        names.iter().filter(|(_, is_dir)| !is_dir).filter_map(|(name, _)| name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())).collect();
    let mut out: Vec<ProfileKind> = Vec::new();
    if has_file("Cargo.toml") {
        out.push(ProfileKind::Rust);
    }
    if has_file("pyproject.toml") || has_file("setup.py") || has_file("setup.cfg") || has_file("requirements.txt") {
        out.push(ProfileKind::Python);
    }
    if has_file("package.json") || has_file("tsconfig.json") {
        out.push(ProfileKind::Js);
    }
    if has_file("go.mod") {
        out.push(ProfileKind::Go);
    }
    if has_file("CMakeLists.txt") || has_file("meson.build") {
        out.push(ProfileKind::Cpp);
    }
    if !out.contains(&ProfileKind::Cpp) {
        let has_cpp = exts.iter().any(|e| matches!(e.as_str(), "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx"));
        let has_c = exts.iter().any(|e| matches!(e.as_str(), "c" | "h"));
        if has_cpp {
            out.push(ProfileKind::Cpp);
        } else if has_c {
            out.push(ProfileKind::C);
        }
    }
    out
}

/// Resolve the effective layout rules for a workspace: user config `[layout]`,
/// trust-gated project `.tea/layout.toml`, and manifest detection. This is
/// the entry point hosts (CLI / RPC / TUI / orchestrator) call.
pub fn resolve_for(workspace: &Path) -> LayoutRules {
    LayoutRules::resolve_for(workspace)
}

/// Like [`resolve_for`] with an explicit config directory.
pub fn resolve_for_in(workspace: &Path, config_dir: &Path) -> LayoutRules {
    LayoutRules::resolve_for_in(workspace, config_dir)
}

/// Effective rules for one workspace (deterministic: derived only from the
/// workspace contents and the resolved configuration).
#[derive(Debug, Clone)]
pub struct LayoutRules {
    pub root: PathBuf,
    /// Default mode resolved from explicit override > project file > user config > `enforce`.
    pub mode: LayoutMode,
    pub auto_clean_scratch: bool,
    /// Detected (or forced) language profiles; empty = generic workspace.
    pub profiles: Vec<ProfileKind>,
    /// True when a project `.tea/layout.toml` was loaded (or a language was forced).
    pub configured: bool,
    pub dirs: DirMap,
    /// Root file patterns that are allowed (glob against the file name).
    pub allow_root_files: Vec<String>,
    /// Top-level directory names allowed by the convention (excludes existing legacy dirs).
    pub declared_root_dirs: BTreeSet<String>,
    /// Top-level directories that already exist (legacy layout is grandfathered for writes).
    pub existing_root_dirs: BTreeSet<String>,
    /// Ignore globs (`vendor/**`, `*.snap`, ...).
    pub ignore: Vec<String>,
    pub scratch_dir: String,
    /// Preferred directory for misplaced source files (e.g. `src`, or a Python package dir).
    pub src_fallback: String,
}

impl LayoutRules {
    /// Rules with the convention disabled (no checks, no prompt section).
    pub fn disabled(root: &Path) -> Self {
        let mut r = Self::build(root, None, Some(LayoutMode::Off), Some(LayoutMode::Off), false);
        r.profiles.clear();
        r
    }

    /// Build rules from an already-parsed project file plus user/explicit modes.
    /// Reads only the workspace directory (manifests + existing top-level dirs).
    pub fn build(root: &Path, project: Option<LayoutFile>, user_mode: Option<LayoutMode>, explicit_mode: Option<LayoutMode>, auto_clean_scratch: bool) -> Self {
        let configured_file = project.is_some();
        let project = project.unwrap_or_default();

        let mut dirs = DirMap::default();
        let overrides = [
            (&project.dirs.src, &mut dirs.src),
            (&project.dirs.tests, &mut dirs.tests),
            (&project.dirs.docs, &mut dirs.docs),
            (&project.dirs.scripts, &mut dirs.scripts),
            (&project.dirs.examples, &mut dirs.examples),
            (&project.dirs.benches, &mut dirs.benches),
            (&project.dirs.fixtures, &mut dirs.fixtures),
            (&project.dirs.assets, &mut dirs.assets),
            (&project.dirs.config, &mut dirs.config),
            (&project.dirs.data, &mut dirs.data),
        ];
        for (value, slot) in overrides {
            if let Some(v) = value.as_deref().and_then(sanitize_rel_dir) {
                *slot = v;
            }
        }
        let scratch_dir = project.scratch_dir.as_deref().and_then(sanitize_rel_dir).unwrap_or_else(|| ".tea/scratch".to_string());

        let language = project.language.as_deref().unwrap_or("auto");
        let forced = forced_profiles(language).unwrap_or_default();
        let profiles = if language.eq_ignore_ascii_case("auto") || language.trim().is_empty() { detect_profiles(root) } else { forced };
        let configured = configured_file || !language.trim().is_empty() && !language.eq_ignore_ascii_case("auto");

        let project_mode = project.mode.as_deref().and_then(|m| LayoutMode::parse(m).ok());
        let mode = explicit_mode.or(project_mode).or(user_mode).unwrap_or(LayoutMode::Enforce);

        let mut allow_root_files: Vec<String> = COMMON_ROOT_FILES.iter().map(|s| s.to_string()).collect();
        let mut declared_root_dirs: BTreeSet<String> = COMMON_ROOT_DIRS.iter().map(|s| s.to_string()).collect();
        for p in &profiles {
            let info = profile_info(*p);
            for f in info.root_files {
                allow_root_files.push(f.to_string());
            }
            for d in info.dirs {
                declared_root_dirs.insert(d.to_string());
            }
        }
        for f in project.allow.root_files.iter().filter_map(|s| sanitize_glob(s)) {
            allow_root_files.push(f);
        }
        for d in project.allow.root_dirs.iter().filter_map(|s| sanitize_name(s)) {
            declared_root_dirs.insert(d);
        }
        // Custom directory map values make their first path segment a valid root dir.
        for v in dirs.values() {
            if let Some(first) = v.split('/').next() {
                if !first.is_empty() {
                    declared_root_dirs.insert(first.to_string());
                }
            }
        }
        // The scratch directory's first segment (usually `.tea`) is always allowed.
        if let Some(first) = scratch_dir.split('/').next() {
            if !first.is_empty() && first.starts_with('.') {
                declared_root_dirs.insert(first.to_string());
            }
        }

        let mut existing_root_dirs: BTreeSet<String> = BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir(root) {
            for e in rd.filter_map(|e| e.ok()) {
                if e.path().is_dir() {
                    existing_root_dirs.insert(e.file_name().to_string_lossy().to_string());
                }
            }
        }

        let ignore = project.ignore.paths.iter().filter_map(|s| sanitize_glob(s)).collect();

        let src_fallback = compute_src_fallback(root, &profiles, &dirs);
        let allow_root_files = dedup(allow_root_files);
        let ignore = dedup(ignore);

        Self {
            root: root.to_path_buf(),
            mode,
            auto_clean_scratch,
            profiles,
            configured,
            dirs,
            allow_root_files,
            declared_root_dirs,
            existing_root_dirs,
            ignore,
            scratch_dir,
            src_fallback,
        }
    }

    /// Resolve rules for a real workspace: user config `[layout]`, trust-gated
    /// project `.tea/layout.toml`, and manifest detection.
    pub fn resolve_for(workspace: &Path) -> Self {
        Self::resolve_for_in(workspace, &tea_config::default_config_dir())
    }

    /// Like [`LayoutRules::resolve_for`] with an explicit config directory
    /// (hosts with an isolated config dir, e.g. RPC tests, pass their own).
    pub fn resolve_for_in(workspace: &Path, config_dir: &Path) -> Self {
        let eff = tea_config::load_effective_in(workspace, config_dir);
        let project = if eff.trusted {
            let path = workspace.join(".tea").join("layout.toml");
            std::fs::read_to_string(path).ok().and_then(|s| toml::from_str::<LayoutFile>(&s).ok())
        } else {
            None
        };
        let user_mode = eff.config.layout.mode.as_deref().and_then(|m| LayoutMode::parse(m).ok());
        let auto_clean = eff.config.layout.auto_clean_scratch.unwrap_or(false);
        Self::build(workspace, project, user_mode, None, auto_clean)
    }

    /// Effective mode for a turn: an explicit per-turn override (`--layout-mode`
    /// / RPC `set_layout_mode`) wins over the resolved default.
    pub fn effective_mode(&self, override_mode: Option<LayoutMode>) -> LayoutMode {
        override_mode.unwrap_or(self.mode)
    }

    pub fn is_generic(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Lenient generic: no manifest detected and no layout file configured —
    /// only naming hygiene / scratch rules are enforced (no location rules).
    pub fn lenient(&self) -> bool {
        self.is_generic() && !self.configured
    }

    pub fn root_file_allowed(&self, name: &str) -> bool {
        self.allow_root_files.iter().any(|p| glob_name(p, name))
    }

    pub fn root_dir_allowed(&self, name: &str) -> bool {
        name.starts_with('.')
            || self.declared_root_dirs.contains(name)
            || self.existing_root_dirs.contains(name)
            || self.scratch_dir.split('/').next() == Some(name)
    }

    /// Which profile owns a code extension (first match in detection order).
    pub fn profile_for_ext(&self, ext: &str) -> Option<ProfileKind> {
        self.profiles.iter().copied().find(|p| profile_info(*p).code_exts.iter().any(|e| e.eq_ignore_ascii_case(ext)))
    }

    pub fn has_profile(&self, kind: ProfileKind) -> bool {
        self.profiles.contains(&kind)
    }

    pub fn ignore_match(&self, rel: &str) -> bool {
        self.ignore.iter().any(|p| glob_path(p, rel))
    }

    pub fn in_scratch(&self, rel: &str) -> bool {
        rel == self.scratch_dir || rel.starts_with(&format!("{}/", self.scratch_dir))
    }

    /// Print the effective rule summary (used by `te layout show`).
    pub fn summarize(&self) -> String {
        let profiles = if self.profiles.is_empty() { "generic".to_string() } else { self.profiles.iter().map(|p| p.label()).collect::<Vec<_>>().join(", ") };
        let mut out = String::new();
        out.push_str(&format!("mode: {}\n", self.mode.as_str()));
        out.push_str(&format!("profiles: {profiles}{}\n", if self.lenient() { " (naming hygiene only — no manifest detected)" } else { "" }));
        out.push_str(&format!("scratch: {}\n", self.scratch_dir));
        out.push_str(&format!(
            "directories: src={} tests={} docs={} scripts={} fixtures={}\n",
            self.dirs.src, self.dirs.tests, self.dirs.docs, self.dirs.scripts, self.dirs.fixtures
        ));
        out.push_str(&format!("allowed root dirs: {}\n", self.declared_root_dirs.iter().cloned().collect::<Vec<_>>().join(", ")));
        if !self.existing_root_dirs.is_empty() {
            out.push_str(&format!("existing (grandfathered) root dirs: {}\n", self.existing_root_dirs.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
        out.push_str(&format!("allowed root files: {}\n", self.allow_root_files.join(", ")));
        if !self.ignore.is_empty() {
            out.push_str(&format!("ignore: {}\n", self.ignore.join(", ")));
        }
        out
    }
}

fn dedup(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for i in items {
        if seen.insert(i.clone()) {
            out.push(i);
        }
    }
    out
}

fn compute_src_fallback(root: &Path, profiles: &[ProfileKind], dirs: &DirMap) -> String {
    let src_exists = root.join(&dirs.src).is_dir();
    if profiles.contains(&ProfileKind::Python) {
        if src_exists {
            return dirs.src.clone();
        }
        // Flat Python layout: a top-level directory containing `__init__.py` is the package.
        if let Ok(rd) = std::fs::read_dir(root) {
            let mut pkgs: Vec<String> = rd
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir() && e.path().join("__init__.py").is_file())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            pkgs.sort();
            if let Some(pkg) = pkgs.into_iter().next() {
                return pkg;
            }
        }
    }
    if profiles.contains(&ProfileKind::Go) && !src_exists {
        // Go has no `src` by default; new files land in `internal/` or `pkg/`.
        if root.join("internal").is_dir() {
            return "internal".to_string();
        }
        if root.join("pkg").is_dir() {
            return "pkg".to_string();
        }
    }
    dirs.src.clone()
}

/// Single-segment glob (`*` and `?`; `**` behaves like `*` here).
pub(crate) fn glob_name(pattern: &str, name: &str) -> bool {
    glob_seg(pattern, name)
}

fn glob_seg(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Iterative backtracking matcher.
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = pi;
            star_ti = ti;
            pi += 1;
        } else if star_pi != usize::MAX {
            pi = star_pi + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Path glob: patterns with `/` match the relative path component-wise, where
/// `**` matches zero or more segments; patterns without `/` match the file name
/// at any depth.
pub(crate) fn glob_path(pattern: &str, rel: &str) -> bool {
    let pat = pattern.replace('\\', "/");
    let rel = normalize_rel(rel);
    if !pat.contains('/') {
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        return glob_name(&pat, name);
    }
    let psegs: Vec<&str> = pat.split('/').collect();
    let tsegs: Vec<&str> = rel.split('/').collect();
    path_match(&psegs, &tsegs)
}

fn path_match(p: &[&str], t: &[&str]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    if p[0] == "**" {
        // Match zero segments or consume one and keep `**`.
        return path_match(&p[1..], t) || (!t.is_empty() && path_match(p, &t[1..]));
    }
    if t.is_empty() {
        return false;
    }
    glob_seg(p[0], t[0]) && path_match(&p[1..], &t[1..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_layout_rules_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mode_parses_and_unknown_is_rejected() {
        assert_eq!(LayoutMode::parse("Enforce").unwrap(), LayoutMode::Enforce);
        assert_eq!(LayoutMode::parse(" fix ").unwrap(), LayoutMode::Fix);
        assert_eq!(LayoutMode::parse("off").unwrap(), LayoutMode::Off);
        assert!(LayoutMode::parse("bogus").unwrap_err().contains("unknown layout mode"));
    }

    #[test]
    fn detects_languages_from_manifests_and_root_sources() {
        let d = tmp("detect");
        assert!(detect_profiles(&d).is_empty());
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        assert_eq!(detect_profiles(&d), vec![ProfileKind::Rust]);
        std::fs::write(d.join("package.json"), "{}").unwrap();
        assert_eq!(detect_profiles(&d), vec![ProfileKind::Rust, ProfileKind::Js]);
        let d2 = tmp("detect_c");
        std::fs::write(d2.join("main.c"), "").unwrap();
        assert_eq!(detect_profiles(&d2), vec![ProfileKind::C]);
        let d3 = tmp("detect_cpp");
        std::fs::write(d3.join("main.cpp"), "").unwrap();
        assert_eq!(detect_profiles(&d3), vec![ProfileKind::Cpp]);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&d2);
        let _ = std::fs::remove_dir_all(&d3);
    }

    #[test]
    fn layout_file_defaults_and_strict_parsing() {
        let bare: LayoutFile = toml::from_str("mode = \"warn\"\n").unwrap();
        assert_eq!(bare.mode.as_deref(), Some("warn"));
        assert!(bare.dirs.src.is_none());
        let full: LayoutFile = toml::from_str(
            "mode = \"enforce\"\nlanguage = \"rust\"\nscratch_dir = \".tea/tmp\"\n[dirs]\nsrc = \"source\"\ntests = \"spec\"\n[allow]\nroot_files = [\"Justfile\"]\nroot_dirs = [\"migrations\"]\n[ignore]\npaths = [\"vendor/**\"]\n",
        )
        .unwrap();
        assert_eq!(full.dirs.src.as_deref(), Some("source"));
        assert_eq!(full.allow.root_dirs, vec!["migrations"]);
        assert!(toml::from_str::<LayoutFile>("modee = \"x\"\n").is_err());
        assert!(toml::from_str::<LayoutFile>("[dirs]\nsauce = \"x\"\n").is_err());
    }

    #[test]
    fn mode_precedence_and_user_config_application() {
        let d = tmp("modes");
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        assert_eq!(r.mode, LayoutMode::Enforce, "default is enforce");
        let r = LayoutRules::build(&d, None, Some(LayoutMode::Warn), None, false);
        assert_eq!(r.mode, LayoutMode::Warn);
        let proj = Some(LayoutFile { mode: Some("fix".into()), ..Default::default() });
        let r = LayoutRules::build(&d, proj.clone(), Some(LayoutMode::Warn), None, false);
        assert_eq!(r.mode, LayoutMode::Fix, "project file beats user config");
        let r = LayoutRules::build(&d, proj, Some(LayoutMode::Warn), Some(LayoutMode::Off), false);
        assert_eq!(r.mode, LayoutMode::Off, "explicit override wins");
        assert_eq!(r.effective_mode(Some(LayoutMode::Warn)), LayoutMode::Warn);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn root_allow_lists_cover_profiles_and_existing_dirs() {
        let d = tmp("allow");
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        std::fs::create_dir_all(d.join("legacy_stuff")).unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        assert!(r.root_file_allowed("Cargo.toml"));
        assert!(r.root_file_allowed("README.md"));
        assert!(r.root_file_allowed("LICENSE-MIT"));
        assert!(!r.root_file_allowed("utils.rs"));
        assert!(r.root_dir_allowed("src"));
        assert!(r.root_dir_allowed("tests"));
        assert!(r.root_dir_allowed("crates"));
        assert!(r.root_dir_allowed("legacy_stuff"), "existing dirs are grandfathered");
        assert!(r.root_dir_allowed(".github"), "dot dirs are allowed");
        assert!(!r.root_dir_allowed("random_new_dir"));
        assert!(!r.ignore_match("vendor/a/b.rs"), "no ignore configured");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn dir_overrides_allow_and_ignore_are_applied() {
        let d = tmp("override");
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        let file: LayoutFile = toml::from_str(
            "language = \"rust\"\nscratch_dir = \".tea/tmp\"\n[dirs]\nsrc = \"source\"\ntests = \"spec\"\n[allow]\nroot_files = [\"Justfile\"]\nroot_dirs = [\"migrate\"]\n[ignore]\npaths = [\"vendor/**\", \"*.snap\"]\n",
        )
        .unwrap();
        let r = LayoutRules::build(&d, Some(file), None, None, false);
        assert_eq!(r.dirs.src, "source");
        assert_eq!(r.dirs.tests, "spec");
        assert_eq!(r.scratch_dir, ".tea/tmp");
        assert!(r.root_file_allowed("Justfile"));
        assert!(r.root_dir_allowed("migrate"));
        assert!(r.root_dir_allowed("source"));
        assert!(r.ignore_match("vendor/deep/file.rs"));
        assert!(r.ignore_match("any/dir/snap.snap"));
        assert!(!r.ignore_match("src/snap.rs"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn generic_is_lenient_only_without_manifest_or_layout_file() {
        let d = tmp("generic");
        let r = LayoutRules::build(&d, None, None, None, false);
        assert!(r.is_generic());
        assert!(r.lenient());
        let r2 = LayoutRules::build(&d, Some(LayoutFile::default()), None, None, false);
        assert!(r2.is_generic());
        assert!(!r2.lenient(), "an explicit layout.toml opts a generic workspace into location rules");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn glob_helpers_match_name_and_path_patterns() {
        assert!(glob_path("vendor/**", "vendor/a/b.rs"));
        assert!(glob_path("vendor/**", "vendor/x.rs"));
        assert!(glob_path("vendor/**", "vendor"));
        assert!(!glob_path("vendor/**", "src/vendor/x.rs"));
        assert!(glob_path("*.snap", "tests/foo.snap"));
        assert!(!glob_path("*.snap", "tests/foo.rs"));
        assert!(glob_name("*.config.*", "vite.config.ts"));
        assert!(glob_name("README*", "README.zh.md"));
        assert!(!glob_name("README*", "LICENSE"));
    }

    #[test]
    fn python_flat_package_becomes_src_fallback() {
        let d = tmp("pyflat");
        std::fs::write(d.join("pyproject.toml"), "").unwrap();
        std::fs::create_dir_all(d.join("myapp")).unwrap();
        std::fs::write(d.join("myapp").join("__init__.py"), "").unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        assert_eq!(r.src_fallback, "myapp");
        let _ = std::fs::remove_dir_all(&d);
    }
}
