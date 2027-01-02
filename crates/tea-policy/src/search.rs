//! What `rg` and `grep` would do, worked out from their command line.
//!
//! Both run without a prompt, so every option must be known: some start a
//! program (`rg --pre`, `ugrep --filter`), others read a file named elsewhere
//! (`-f`). Unknown options fall back to Ask, so a new release can never add an
//! option that slips through.

use crate::holds_credentials;
use crate::wildcard::has_wildcard;
use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use ignore::WalkBuilder;
use std::path::{Path, PathBuf};

/// Larger trees are not worth the wait: ask instead.
const MAX_WALK: usize = 100_000;

/// Long name, short name (`-` when there is none), and whether a value follows.
type OptionSpec = (&'static str, char, bool);

const RG_OPTIONS: &[OptionSpec] = &[
    ("after-context", 'A', true),
    ("before-context", 'B', true),
    ("byte-offset", 'b', false),
    ("case-sensitive", 's', false),
    ("color", '-', true),
    ("colors", '-', true),
    ("column", '-', false),
    ("context", 'C', true),
    ("count", 'c', false),
    ("count-matches", '-', false),
    ("encoding", 'E', true),
    ("files", '-', false),
    ("files-with-matches", 'l', false),
    ("files-without-match", '-', false),
    ("fixed-strings", 'F', false),
    ("glob", 'g', true),
    ("glob-case-insensitive", '-', false),
    ("heading", '-', false),
    ("help", 'h', false),
    ("hidden", '.', false),
    ("iglob", '-', true),
    ("ignore-case", 'i', false),
    ("invert-match", 'v', false),
    ("json", '-', false),
    ("line-number", 'n', false),
    ("line-regexp", 'x', false),
    ("max-columns", 'M', true),
    ("max-count", 'm', true),
    ("max-depth", 'd', true),
    ("max-filesize", '-', true),
    ("multiline", 'U', false),
    ("multiline-dotall", '-', false),
    ("no-filename", 'I', false),
    ("no-heading", '-', false),
    ("no-ignore", '-', false),
    ("no-ignore-vcs", '-', false),
    ("no-line-number", 'N', false),
    ("no-messages", '-', false),
    ("null", '0', false),
    ("only-matching", 'o', false),
    ("passthru", '-', false),
    ("pcre2", 'P', false),
    ("pretty", 'p', false),
    ("quiet", 'q', false),
    ("regexp", 'e', true),
    ("replace", 'r', true),
    ("smart-case", 'S', false),
    ("sort", '-', true),
    ("sortr", '-', true),
    ("stats", '-', false),
    ("text", 'a', false),
    ("threads", 'j', true),
    ("trim", '-', false),
    ("type", 't', true),
    ("type-list", '-', false),
    ("type-not", 'T', true),
    ("unrestricted", 'u', false),
    ("version", 'V', false),
    ("vimgrep", '-', false),
    ("with-filename", 'H', false),
    ("word-regexp", 'w', false),
];

const GREP_OPTIONS: &[OptionSpec] = &[
    ("after-context", 'A', true),
    ("basic-regexp", 'G', false),
    ("before-context", 'B', true),
    ("binary", 'U', false),
    ("binary-files", '-', true),
    ("binary-files=without-match", 'I', false),
    ("byte-offset", 'b', false),
    ("color", '-', false),
    ("colour", '-', false),
    ("context", 'C', true),
    ("count", 'c', false),
    ("dereference-recursive", 'R', false),
    ("devices", 'D', true),
    ("directories", 'd', true),
    ("exclude", '-', true),
    ("exclude-dir", '-', true),
    ("extended-regexp", 'E', false),
    ("files-with-matches", 'l', false),
    ("files-without-match", 'L', false),
    ("fixed-strings", 'F', false),
    ("help", '-', false),
    ("ignore-case", 'i', false),
    ("include", '-', true),
    ("initial-tab", 'T', false),
    ("invert-match", 'v', false),
    ("label", '-', true),
    ("line-buffered", '-', false),
    ("line-number", 'n', false),
    ("line-regexp", 'x', false),
    ("max-count", 'm', true),
    ("no-filename", 'h', false),
    ("no-ignore-case", '-', false),
    ("no-messages", 's', false),
    ("null", 'Z', false),
    ("null-data", 'z', false),
    ("only-matching", 'o', false),
    ("perl-regexp", 'P', false),
    ("quiet", 'q', false),
    ("recursive", 'r', false),
    ("regexp", 'e', true),
    ("silent", '-', false),
    ("text", 'a', false),
    ("version", 'V', false),
    ("with-filename", 'H', false),
    ("word-regexp", 'w', false),
];

/// The word after an option that needs a value. Versions disagree on whether a
/// word with a leading dash is that value or the next option; only the pattern
/// after `-e` is clear.
fn separate_value<'a>(option: &str, word: Option<&'a str>) -> Option<Option<&'a str>> {
    let unclear = option != "regexp" && word.is_some_and(|word| word.starts_with('-'));
    (!unclear).then_some(word)
}

/// A search command line, split the way the program itself reads it.
#[derive(Default)]
struct Search<'a> {
    options: Vec<(&'static str, Option<&'a str>)>,
    operands: Vec<&'a str>,
}

impl<'a> Search<'a> {
    /// `None` when an option is unknown.
    fn parse(specs: &'static [OptionSpec], digits_are_context: bool, args: &'a [String]) -> Option<Self> {
        let mut search = Self::default();
        let mut rest = args.iter().map(String::as_str);
        while let Some(arg) = rest.next() {
            if arg == "--" {
                search.operands.extend(rest);
                break;
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (typed, attached) = long.split_once('=').map_or((long, None), |(name, value)| (name, Some(value)));
                let (name, _, takes_value) = specs.iter().find(|spec| spec.0 == typed)?;
                let value = if attached.is_none() && *takes_value { separate_value(name, rest.next())? } else { attached };
                search.options.push((name, value));
            } else if arg.len() > 1 && arg.starts_with('-') {
                for (at, short) in arg.char_indices().skip(1) {
                    if digits_are_context && short.is_ascii_digit() {
                        continue;
                    }
                    let (name, _, takes_value) = specs.iter().find(|spec| spec.1 == short && short != '-')?;
                    if !takes_value {
                        search.options.push((name, None));
                        continue;
                    }
                    let attached = &arg[at + short.len_utf8()..];
                    let value = if attached.is_empty() { separate_value(name, rest.next())? } else { Some(attached.strip_prefix('=').unwrap_or(attached)) };
                    search.options.push((name, value));
                    break;
                }
            } else {
                search.operands.push(arg);
            }
        }
        Some(search)
    }

    fn count(&self, name: &str) -> usize {
        self.options.iter().filter(|(option, _)| *option == name).count()
    }

    fn has(&self, name: &str) -> bool {
        self.count(name) > 0
    }

    /// The files and folders to search; the first operand is the pattern,
    /// unless `-e` gave one. A wildcard counts as the folder it is in.
    fn starts(&self, cwd: &Path) -> Vec<PathBuf> {
        let paths = self.operands.iter().skip(usize::from(!self.has("regexp")));
        let mut starts: Vec<PathBuf> = paths
            .map(|path| cwd.join(Path::new(path).components().take_while(|c| !has_wildcard(&c.as_os_str().to_string_lossy())).collect::<PathBuf>()))
            .collect();
        if starts.is_empty() {
            starts.push(cwd.to_path_buf());
        }
        starts
    }

    fn walk(&self, cwd: &Path) -> WalkBuilder {
        let starts = self.starts(cwd);
        let mut builder = WalkBuilder::new(&starts[0]);
        starts[1..].iter().for_each(|start| {
            builder.add(start);
        });
        // Every repository has these. Their contents are not the user's
        // secrets, and asking for each search in a repository helps nobody.
        builder.filter_entry(|entry| entry.depth() == 0 || !matches!(entry.file_name().to_str(), Some(".git" | ".tea" | "node_modules" | "target")));
        builder
    }

    /// The files `rg` reads: the same library, with the same settings.
    fn rg_walk(&self, cwd: &Path) -> Result<WalkBuilder, ignore::Error> {
        let configured = std::env::var_os("RIPGREP_CONFIG_PATH").is_some();
        let unrestricted = self.count("unrestricted");
        let no_ignore = configured || unrestricted > 0 || self.has("no-ignore") || self.has("no-ignore-vcs");
        let mut globs = OverrideBuilder::new(cwd);
        let mut types = TypesBuilder::new();
        types.add_defaults();
        for (name, value) in &self.options {
            let value = value.unwrap_or_default();
            match *name {
                "glob" | "iglob" => {
                    globs.case_insensitive(*name == "iglob" || self.has("glob-case-insensitive"))?.add(value)?;
                }
                "type" => {
                    types.select(value);
                }
                "type-not" => {
                    types.negate(value);
                }
                _ => {}
            }
        }
        let mut builder = self.walk(cwd);
        builder.standard_filters(!no_ignore).hidden(!(configured || unrestricted > 1 || self.has("hidden")));
        builder.overrides(globs.build()?).types(types.build()?);
        if !no_ignore {
            builder.add_custom_ignore_filename(".rgignore");
        }
        Ok(builder)
    }

    /// The files a recursive `grep` reads: all of them, or those that match
    /// `--include`. That option only limits the search when no `--exclude`
    /// comes first; other filters are left out, so this may list too many.
    fn grep_walk(&self, cwd: &Path) -> Result<WalkBuilder, ignore::Error> {
        let mut globs = OverrideBuilder::new(cwd);
        let filters: Vec<_> = self.options.iter().filter(|(name, _)| matches!(*name, "include" | "exclude")).collect();
        if filters.first().is_some_and(|(name, _)| *name == "include") {
            for (_, value) in filters.iter().filter(|(name, _)| *name == "include") {
                globs.add(value.unwrap_or_default())?;
            }
        }
        let mut builder = self.walk(cwd);
        builder.standard_filters(false).overrides(globs.build()?);
        Ok(builder)
    }
}

/// True when this `rg` or `grep` only prints matches from files that do not
/// hold credentials. The caller has already checked the paths themselves.
pub(crate) fn reads_only_ordinary_files(program: &str, args: &[String], cwd: &Path) -> bool {
    let walk = if program == "rg" {
        let Some(search) = Search::parse(RG_OPTIONS, false, args) else { return false };
        if ["files", "type-list", "help", "version"].iter().any(|name| search.has(name)) {
            return true;
        }
        search.rg_walk(cwd)
    } else {
        let Some(search) = Search::parse(GREP_OPTIONS, true, args) else { return false };
        if search.has("dereference-recursive") {
            return false;
        }
        if !search.has("recursive") && !search.options.contains(&("directories", Some("recurse"))) {
            return true;
        }
        search.grep_walk(cwd)
    };
    let Ok(walk) = walk else { return false };
    let mut seen = 0usize;
    !walk.build().any(|entry| {
        seen += 1;
        seen > MAX_WALK || entry.is_ok_and(|entry| holds_credentials(&entry.file_name().to_string_lossy()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    /// A workspace with one hidden secret, one visible secret in `keys/`, and code.
    fn workspace(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tea_policy_search_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["src", "keys", "clean", "node_modules/x"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [".env", ".env.example", "src/main.rs", "src/.env.local", "keys/server.pem", "clean/a.txt", "node_modules/x/key.pem"] {
            fs::write(root.join(file), "KEY=1\n").unwrap();
        }
        root
    }

    fn verdicts(root: &Path, program: &str, lines: &[&str], quiet: bool) {
        for line in lines {
            assert_eq!(reads_only_ordinary_files(program, &args(line), root), quiet, "{program} {line}");
        }
    }

    #[test]
    fn rg_is_judged_by_the_files_it_reads() {
        let root = workspace("rg");
        verdicts(&root, "rg", &["KEY src clean", "KEY -g *.rs", "-trust KEY", "--files --hidden", "-uuu KEY clean", "-e KEY clean"], true);
        verdicts(
            &root,
            "rg",
            &[
                "KEY",
                "KEY keys",
                "KEY k*",
                "--hidden KEY src",
                "-. KEY src",
                "-uu KEY src",
                "KEY src -g *",
                "KEY src --glob=.e*",
                "KEY --iglob *.PEM",
                "-g src/** KEY src",
            ],
            false,
        );
        // `src` is the pattern here, not the folder: the search covers everything.
        verdicts(&root, "rg", &["src"], false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ignore_files_decide_like_they_do_for_rg() {
        let root = workspace("ignore");
        verdicts(&root, "rg", &["KEY src"], true);
        // A repository can ship a file that makes `rg` read hidden files.
        fs::write(root.join("src/.rgignore"), "!.env.local\n").unwrap();
        verdicts(&root, "rg", &["KEY src"], false);
        fs::write(root.join(".ignore"), "keys/\n").unwrap();
        fs::remove_file(root.join("src/.rgignore")).unwrap();
        verdicts(&root, "rg", &["KEY"], true);
        verdicts(&root, "rg", &["-u KEY"], false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recursive_grep_is_judged_by_the_files_it_reads() {
        let root = workspace("grep");
        verdicts(&root, "grep", &["KEY src/main.rs", "-rn KEY clean", "-rn --include=*.rs KEY .", "-n -3 KEY src/main.rs"], true);
        verdicts(
            &root,
            "grep",
            &[
                "-rn KEY .",
                "-r KEY",
                "KEY . -r",
                "-d recurse KEY .",
                "-drecurse KEY .",
                "-R KEY clean",
                "-r --include=* KEY .",
                "-r --exclude=x --include=*.rs KEY .",
            ],
            false,
        );
        // Vendored folders are skipped on the way, but not when named directly.
        verdicts(&root, "grep", &["-rn KEY clean node_modules"], false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn options_that_start_programs_or_are_unknown_are_never_quiet() {
        let root = workspace("options");
        let rg =
            ["--pre=./x KEY clean", "--hostname-bin ./x KEY clean", "-z KEY clean", "-L KEY clean", "-nf list clean", "-nz KEY clean", "--brand-new KEY clean"];
        verdicts(&root, "rg", &rg, false);
        verdicts(&root, "rg", &["-g --pre=./x KEY clean", "--sort --pre=./x KEY clean"], false);
        verdicts(&root, "rg", &["-e -> clean", "-- -> clean"], true);
        verdicts(&root, "grep", &["--filter=*:./x KEY clean/a.txt", "-f list clean/a.txt", "--recurs KEY ."], false);
        let _ = fs::remove_dir_all(&root);
    }
}
