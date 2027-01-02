//! The configuration: `.tea/layout.toml` parsing and resolution into
//! [`LayoutRules`].

use crate::project::{extension, Listing, Project};
use serde::{Deserialize, Serialize};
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

/// A language a project is written in, as far as its manifests tell.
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

impl LayoutFile {
    /// The file of a workspace, if it has one.
    fn read(workspace: &Path, trusted: bool) -> Result<Option<Self>, String> {
        let text = match std::fs::read_to_string(workspace.join(".tea").join("layout.toml")) {
            Ok(_) if !trusted => return Err("this workspace is not trusted (run `te trust allow`)".to_string()),
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        toml::from_str(&text).map(Some).map_err(|e| {
            let line = e.span().and_then(|span| text.get(..span.start)).map_or(1, |before| before.matches('\n').count() + 1);
            format!("line {line}: {}", e.message())
        })
    }
}

/// The configuration of one workspace. What the project looks like is read
/// from the disk at every check.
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
    /// The folders as they were when the rules were built.
    pub dirs: DirMap,
    /// `[allow] root_files`: patterns for file names that may be at the top level.
    pub allow_root_files: Vec<String>,
    /// `[allow] root_dirs`: top-level folders that are fine as they are.
    pub allow_root_dirs: Vec<String>,
    /// Ignore globs (`vendor/**`, `*.snap`, ...).
    pub ignore: Vec<String>,
    pub scratch_dir: String,
    /// `[dirs]` of the layout file: these win over what is on the disk.
    pub(crate) overrides: LayoutDirsFile,
    pub(crate) source_unknown: bool,
    /// What the user has set without effect, and why.
    pub problem: Option<String>,
}

impl LayoutRules {
    /// Rules with the convention disabled (no checks, no prompt section).
    pub fn disabled(root: &Path) -> Self {
        let mut rules = Self::build(root, None, Some(LayoutMode::Off), Some(LayoutMode::Off), false);
        rules.profiles.clear();
        rules
    }

    /// Build rules from an already-parsed project file plus user/explicit modes.
    pub fn build(root: &Path, project: Option<LayoutFile>, user_mode: Option<LayoutMode>, explicit_mode: Option<LayoutMode>, auto_clean_scratch: bool) -> Self {
        let has_file = project.is_some();
        let project = project.unwrap_or_default();
        let language = project.language.as_deref().unwrap_or("auto").trim();
        let auto = language.is_empty() || language.eq_ignore_ascii_case("auto");
        let project_mode = project.mode.as_deref().and_then(|m| LayoutMode::parse(m).ok());
        let globs = |values: &[String]| values.iter().filter_map(|s| sanitize_glob(s)).collect();
        let d = &project.dirs;
        let clean = |value: &Option<String>| value.as_deref().and_then(sanitize_rel_dir);
        let overrides = LayoutDirsFile {
            src: clean(&d.src),
            tests: clean(&d.tests),
            docs: clean(&d.docs),
            scripts: clean(&d.scripts),
            examples: clean(&d.examples),
            benches: clean(&d.benches),
            fixtures: clean(&d.fixtures),
            assets: clean(&d.assets),
            config: clean(&d.config),
            data: clean(&d.data),
        };
        let mut rules = Self {
            root: root.to_path_buf(),
            mode: explicit_mode.or(project_mode).or(user_mode).unwrap_or(LayoutMode::Enforce),
            auto_clean_scratch,
            profiles: if auto { detect_profiles(root) } else { forced_profiles(language) },
            configured: has_file || !auto,
            dirs: DirMap::default(),
            allow_root_files: globs(&project.allow.root_files),
            allow_root_dirs: project.allow.root_dirs.iter().filter_map(|s| sanitize_name(s)).collect(),
            ignore: globs(&project.ignore.paths),
            scratch_dir: clean(&project.scratch_dir).unwrap_or_else(|| ".tea/scratch".to_string()),
            overrides,
            source_unknown: false,
            problem: None,
        };
        (rules.dirs, rules.source_unknown) = rules.find_dirs();
        rules
    }

    /// The folder map for the disk as it is, and whether the source folder is unknown.
    fn find_dirs(&self) -> (DirMap, bool) {
        let project = Project::read(self);
        let package = project.package(&[]);
        let language = match self.profiles.first() {
            Some(ProfileKind::Rust) => "rust",
            Some(ProfileKind::Python) => "python",
            Some(ProfileKind::Js) => "js",
            _ => "",
        };
        let source = package.source(language);
        let o = &self.overrides;
        let defaults = DirMap::default();
        let pick = |value: &Option<String>, default: String| value.clone().unwrap_or(default);
        let unknown = source.is_none();
        let dirs = DirMap {
            src: source.unwrap_or(defaults.src),
            tests: package.tests(),
            docs: package.docs(),
            scripts: package.scripts(),
            examples: pick(&o.examples, defaults.examples),
            benches: pick(&o.benches, defaults.benches),
            fixtures: pick(&o.fixtures, defaults.fixtures),
            assets: package.assets(),
            config: pick(&o.config, defaults.config),
            data: package.data(),
        };
        (dirs, unknown)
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
        let mut problem = None;
        let project = LayoutFile::read(workspace, eff.trusted).unwrap_or_else(|e| {
            problem = Some(format!("`.tea/layout.toml` is not in use: {e}"));
            None
        });
        let mut mode = |value: &Option<String>, place: &str| {
            let mode = LayoutMode::parse(value.as_deref()?);
            mode.map_err(|e| problem = Some(format!("`mode` in {place} is not in use: {e}"))).ok()
        };
        let user_mode = mode(&eff.config.layout.mode, "`[layout]` of the configuration");
        if let Some(project) = &project {
            mode(&project.mode, "`.tea/layout.toml`");
        }
        let auto_clean = eff.config.layout.auto_clean_scratch.unwrap_or(false);
        Self { problem, ..Self::build(workspace, project, user_mode, None, auto_clean) }
    }

    /// Effective mode for a turn: an explicit per-turn override (`--layout-mode`
    /// / RPC `set_layout_mode`) wins over the resolved default.
    pub fn effective_mode(&self, override_mode: Option<LayoutMode>) -> LayoutMode {
        override_mode.unwrap_or(self.mode)
    }

    /// True when the folder is no project: no manifest and no layout file.
    pub fn lenient(&self) -> bool {
        !self.configured && !Listing::read(&self.root).is_project()
    }

    pub(crate) fn allows_root_file(&self, name: &str) -> bool {
        self.allow_root_files.iter().any(|p| glob_name(p, name))
    }

    pub(crate) fn allows_root_dir(&self, name: &str) -> bool {
        self.allow_root_dirs.iter().any(|d| d == name)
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
        let note = if self.lenient() { " (no project: only names are checked)" } else { "" };
        let d = &self.dirs;
        let mut out = format!("mode: {}\nprofiles: {profiles}{note}\nscratch: {}\n", self.mode.as_str(), self.scratch_dir);
        out.push_str(&format!("directories: src={} tests={} docs={} scripts={} assets={} data={}\n", d.src, d.tests, d.docs, d.scripts, d.assets, d.data));
        let lists = [("allowed root files", &self.allow_root_files), ("allowed root dirs", &self.allow_root_dirs), ("ignore", &self.ignore)];
        for (label, values) in lists.into_iter().filter(|(_, values)| !values.is_empty()) {
            out.push_str(&format!("{label}: {}\n", values.join(", ")));
        }
        out
    }
}

/// Normalize a relative path: forward slashes, no leading `./`, no trailing `/`.
pub fn normalize_rel(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    // Trimming and stripping a trailing `/` can expose more of either
    // ("a /" -> "a ", "// /" -> "//" -> "/"), so iterate to a fixed point to
    // keep the result canonical and idempotent.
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

/// The profile that `language = "..."` asks for; `generic` and unknown values have none.
fn forced_profiles(language: &str) -> Vec<ProfileKind> {
    match language.to_ascii_lowercase().as_str() {
        "rust" => vec![ProfileKind::Rust],
        "python" | "py" => vec![ProfileKind::Python],
        "typescript" | "javascript" | "ts" | "js" => vec![ProfileKind::Js],
        "go" | "golang" => vec![ProfileKind::Go],
        "c" => vec![ProfileKind::C],
        "cpp" | "c++" | "cxx" => vec![ProfileKind::Cpp],
        _ => Vec::new(),
    }
}

/// The languages that the manifests at the root (or, for C and C++, the root
/// sources) show.
fn detect_profiles(root: &Path) -> Vec<ProfileKind> {
    const MANIFESTS: &[(ProfileKind, &[&str])] = &[
        (ProfileKind::Rust, &["Cargo.toml"]),
        (ProfileKind::Python, &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt"]),
        (ProfileKind::Js, &["package.json", "tsconfig.json"]),
        (ProfileKind::Go, &["go.mod"]),
        (ProfileKind::Cpp, &["CMakeLists.txt", "meson.build"]),
    ];
    let top = Listing::read(root);
    let found = MANIFESTS.iter().filter(|(_, names)| names.iter().any(|n| top.has_file(n)));
    let mut out: Vec<ProfileKind> = found.map(|(kind, _)| *kind).collect();
    if !out.contains(&ProfileKind::Cpp) {
        let any = |exts: &[&str]| top.files.iter().any(|f| exts.contains(&extension(f).as_str()));
        if any(&["cpp", "cc", "cxx", "hpp", "hh", "hxx"]) {
            out.push(ProfileKind::Cpp);
        } else if any(&["c", "h"]) {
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

    #[test]
    fn mode_parses_and_unknown_is_rejected() {
        assert_eq!(LayoutMode::parse("Enforce").unwrap(), LayoutMode::Enforce);
        assert_eq!(LayoutMode::parse(" fix ").unwrap(), LayoutMode::Fix);
        assert_eq!(LayoutMode::parse("off").unwrap(), LayoutMode::Off);
        assert!(LayoutMode::parse("bogus").unwrap_err().contains("unknown layout mode"));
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
        let d = std::env::temp_dir().join(format!("tea_layout_modes_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        assert_eq!(r.mode, LayoutMode::Enforce);
        let r = LayoutRules::build(&d, Some(LayoutFile::default()), None, None, false);
        assert_eq!(r.mode, LayoutMode::Enforce, "a project file opts into enforcement");
        let r = LayoutRules::build(&d, None, Some(LayoutMode::Enforce), None, false);
        assert_eq!(r.mode, LayoutMode::Enforce, "user config can opt into enforcement");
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
}
