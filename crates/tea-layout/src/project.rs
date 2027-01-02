//! What a workspace looks like on the disk right now: its packages with their
//! folders and languages, and which files are the user's own.

use crate::check::FOREIGN_DIRS;
use crate::ledger::agent_created_files;
use crate::rules::LayoutRules;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

/// A family of source extensions and the files that show a project uses it.
pub(crate) struct Language {
    pub name: &'static str,
    exts: &'static [&'static str],
    manifests: &'static [&'static str],
}

const fn language(name: &'static str, exts: &'static [&'static str], manifests: &'static [&'static str]) -> Language {
    Language { name, exts, manifests }
}

const LANGUAGES: &[Language] = &[
    language("rust", &["rs"], &["Cargo.toml"]),
    language("python", &["py", "pyi"], &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", "manage.py", "Pipfile"]),
    language("js", &["js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "vue", "svelte", "astro"], &["package.json", "tsconfig.json", "deno.json"]),
    language("go", &["go"], &["go.mod"]),
    language("c", &["c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "inl", "m", "mm"], &["CMakeLists.txt", "meson.build"]),
    language("java", &["java", "kt", "kts", "scala"], &["pom.xml", "build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]),
    language("swift", &["swift"], &["Package.swift"]),
    language("csharp", &["cs"], &[]),
    language("ruby", &["rb"], &["Gemfile"]),
    language("php", &["php"], &["composer.json"]),
    language("dart", &["dart"], &["pubspec.yaml"]),
    language("elixir", &["ex", "exs"], &["mix.exs"]),
    language("perl", &["pl", "pm"], &[]),
    language("lua", &["lua"], &[]),
    language("r", &["r"], &[]),
    language("other", &["jl", "erl", "hrl", "hs", "ml", "mli", "fs", "fsx", "clj", "cljs", "sql", "zig", "nim", "v", "d", "elm", "rkt", "scm"], &[]),
];

const MANIFEST_EXTS: &[&str] = &[".csproj", ".sln"];
/// Manifests that folders inside of a package have as well.
const INNER_MANIFESTS: &[&str] = &["tsconfig.json", "CMakeLists.txt", "meson.build", "setup.cfg"];

/// Folder names that can hold the source code; all but the first must contain code.
const SOURCE_DIRS: &[&str] = &["src", "lib", "app", "source", "Sources"];
const TEST_DIRS: &[&str] = &["tests", "test", "spec", "__tests__"];
const DOC_DIRS: &[&str] = &["docs", "doc", "documentation", "文档"];
const SCRIPT_DIRS: &[&str] = &["scripts", "script", "tools", "bin", "hack", "ci"];
const DATA_DIRS: &[&str] = &["data", "dataset", "datasets"];
const ASSET_DIRS: &[&str] = &["assets", "static", "public", "resources", "images", "img"];
/// Folders that can hold code without being the program.
const SIDE_DIRS: &str = "examples example samples demos benches benchmarks fixtures testdata templates template e2e cypress fuzz";

pub(crate) fn language_of(ext: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.exts.contains(&ext))
}

/// The names in one folder, sorted.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub files: Vec<String>,
    pub folders: Vec<String>,
}

impl Listing {
    /// A folder that cannot be read holds nothing.
    pub fn read(dir: &Path) -> Self {
        let mut listing = Self::default();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_folder = entry.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink() && entry.path().is_dir());
            if is_folder {
                listing.folders.push(name);
            } else {
                listing.files.push(name);
            }
        }
        listing.files.sort();
        listing.folders.sort();
        listing
    }

    pub fn has_file(&self, name: &str) -> bool {
        self.files.iter().any(|f| f == name)
    }

    pub fn has_folder(&self, name: &str) -> bool {
        self.folders.iter().any(|f| f == name)
    }

    fn manifests(&self) -> impl Iterator<Item = &str> {
        let is_manifest = |name: &str| LANGUAGES.iter().any(|l| l.manifests.contains(&name)) || MANIFEST_EXTS.iter().any(|e| name.ends_with(e));
        self.files.iter().map(String::as_str).filter(move |name| is_manifest(name))
    }

    /// Whether the workspace with these names at its top level is a project.
    pub fn is_project(&self) -> bool {
        self.manifests().next().is_some()
    }
}

/// The workspace at the time of one check or audit; each folder is read once.
pub(crate) struct Project<'a> {
    pub rules: &'a LayoutRules,
    agent_files: HashSet<String>,
    listings: RefCell<HashMap<String, Rc<Listing>>>,
}

impl<'a> Project<'a> {
    pub fn read(rules: &'a LayoutRules) -> Self {
        let agent_files = agent_created_files(&rules.root).into_iter().map(|e| e.path).collect();
        Self { rules, agent_files, listings: RefCell::default() }
    }

    /// The folder at `dir`, relative to the root (empty for the root).
    pub fn listing(&self, dir: &str) -> Rc<Listing> {
        let mut listings = self.listings.borrow_mut();
        listings.entry(dir.to_string()).or_insert_with(|| Rc::new(Listing::read(&self.rules.root.join(dir)))).clone()
    }

    pub fn has_folder(&self, path: &str) -> bool {
        self.rules.root.join(path).is_dir()
    }

    /// Whether the user, and not the agent, made the file.
    pub fn is_own(&self, path: &str) -> bool {
        !self.agent_files.contains(path)
    }

    /// The first source file in `dir` or at most `depth` folders below it.
    pub fn find_code(&self, dir: &str, depth: usize) -> Option<String> {
        let listing = self.listing(dir);
        if let Some(file) = listing.files.iter().find(|f| language_of(&extension(f)).is_some()) {
            return Some(join(dir, file));
        }
        let deeper = depth.checked_sub(1)?;
        listing.folders.iter().find_map(|f| self.find_code(&join(dir, f), deeper))
    }

    fn holds_code(&self, dir: &str) -> bool {
        self.find_code(dir, 2).is_some()
    }

    /// The innermost package around `folders`, or else the workspace itself.
    pub fn package(&self, folders: &[&str]) -> Package<'_> {
        // A source folder belongs to the package around it, and what is in
        // folders such as `examples/` or `docs/` is none of the program.
        let inside = folders.iter().take_while(|f| !is_side_folder(f) && !SOURCE_DIRS.contains(f)).count();
        let is_package = |dir: &String| {
            let listing = self.listing(dir);
            // A folder that Python imports is part of a program, whatever else is in it.
            let has_manifest = listing.manifests().any(|m| !INNER_MANIFESTS.contains(&m));
            has_manifest && !listing.has_file("__init__.py")
        };
        let dir = (1..=inside).rev().map(|i| folders[..i].join("/")).find(is_package).unwrap_or_default();
        let top = self.listing(&dir);
        Package { project: self, is_project: !dir.is_empty() || self.rules.configured || top.is_project(), dir, top }
    }
}

/// A folder with a manifest, or the workspace itself. The folders that it
/// names are relative to the workspace.
pub(crate) struct Package<'a> {
    project: &'a Project<'a>,
    /// Empty for the workspace itself.
    pub dir: String,
    pub top: Rc<Listing>,
    /// Without a manifest or a layout file, a workspace is just a folder.
    pub is_project: bool,
}

impl Package<'_> {
    pub fn is_root(&self) -> bool {
        self.dir.is_empty()
    }

    /// How many folders lead to it.
    pub fn depth(&self) -> usize {
        self.dir.split('/').filter(|part| !part.is_empty()).count()
    }

    /// `[dirs]` of the layout file, else the first of `names` that exists, else the first name.
    fn folder(&self, configured: &Option<String>, names: &[&str]) -> String {
        if let Some(configured) = configured.as_ref().filter(|_| self.is_root()) {
            return configured.clone();
        }
        join(&self.dir, names.iter().find(|n| self.top.has_folder(n)).unwrap_or(&names[0]))
    }

    /// Like `folder`, but a package without its own one uses that of the workspace.
    fn shared_folder(&self, configured: &Option<String>, names: &[&str]) -> String {
        if names.iter().any(|n| self.top.has_folder(n)) {
            return self.folder(configured, names);
        }
        self.project.package(&[]).folder(configured, names)
    }

    pub fn tests(&self) -> String {
        self.folder(&self.project.rules.overrides.tests, TEST_DIRS)
    }

    pub fn docs(&self) -> String {
        self.shared_folder(&self.project.rules.overrides.docs, DOC_DIRS)
    }

    pub fn scripts(&self) -> String {
        self.shared_folder(&self.project.rules.overrides.scripts, SCRIPT_DIRS)
    }

    pub fn data(&self) -> String {
        self.folder(&self.project.rules.overrides.data, DATA_DIRS)
    }

    pub fn assets(&self) -> String {
        self.folder(&self.project.rules.overrides.assets, ASSET_DIRS)
    }

    /// Where source code of `language` goes; `None` when the package does not tell.
    pub fn source(&self, language: &str) -> Option<String> {
        if let Some(configured) = self.project.rules.overrides.src.as_ref().filter(|_| self.is_root()) {
            return Some(configured.clone());
        }
        let has = |name: &str| self.top.has_folder(name);
        let holds_code = |name: &str| self.project.holds_code(&join(&self.dir, name));
        let usual = match language {
            "java" | "swift" | "csharp" => return None,
            // Cargo looks nowhere else.
            "rust" => return (has("src") || !has("crates")).then(|| join(&self.dir, "src")),
            "ruby" | "dart" | "elixir" => "lib",
            _ => "src",
        };
        if language == "python" {
            let base = if has("src") { join(&self.dir, "src") } else { self.dir.clone() };
            match self.python_packages(&base).as_slice() {
                [only] => return Some(only.clone()),
                [_, _, ..] if !has("src") => return None,
                _ => {}
            }
        }
        if let Some(found) = SOURCE_DIRS.iter().find(|dir| has(dir) && (**dir == "src" || holds_code(dir))) {
            return Some(join(&self.dir, found));
        }
        // Its code is in folders of its own, such as `routes/` and `models/`.
        let own = self.top.folders.iter().any(|dir| !is_side_folder(dir) && holds_code(dir));
        (!own).then(|| join(&self.dir, usual))
    }

    fn python_packages(&self, base: &str) -> Vec<String> {
        let listing = self.project.listing(base);
        let folders = listing.folders.iter().filter(|f| !is_side_folder(f)).map(|f| join(base, f));
        folders.filter(|dir| self.project.listing(dir).has_file("__init__.py")).collect()
    }

    /// The source folder of `language`, if it is there and holds code.
    pub fn source_with_code(&self, language: &str) -> Option<String> {
        self.source(language).filter(|dir| self.project.holds_code(dir))
    }

    /// True unless the package is clearly written in other languages than `language`.
    pub fn uses(&self, language: &Language) -> bool {
        let declared = |l: &Language| l.manifests.iter().any(|m| self.top.has_file(m));
        declared(language) || !LANGUAGES.iter().any(declared)
    }
}

/// Folders next to the program: tests, documents, tools, generated files and the like.
fn is_side_folder(name: &str) -> bool {
    let named = [TEST_DIRS, DOC_DIRS, SCRIPT_DIRS, DATA_DIRS, ASSET_DIRS].iter().any(|names| names.contains(&name));
    named || name.starts_with('.') || listed(SIDE_DIRS, name) || listed(FOREIGN_DIRS, name)
}

/// Whether `word` is one of the space-separated `words`.
pub(crate) fn listed(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|w| w == word)
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The lower-case extension, empty for names like `Makefile` or `.env`.
pub(crate) fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}
