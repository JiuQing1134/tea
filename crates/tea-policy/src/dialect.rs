//! Quoting rules of the shell that will really run a command.
//!
//! The analyzer must split a command exactly where the shell does. `cmd.exe`
//! only knows double quotes: in `rg 'x & whoami & '` it sees three commands,
//! while a POSIX shell sees one. The dialect is a parameter (not `cfg!`), so
//! the Windows rules are covered by tests on every platform.

use std::path::Path;

/// Quoting and escaping rules used while scanning a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    /// `sh -c`: single and double quotes, backslash escapes.
    Posix,
    /// `cmd /C`: double quotes only, caret escapes.
    Cmd,
    /// Text handed on by `cmd` to PowerShell or a POSIX shell: both quotes.
    CmdNested,
}

impl Dialect {
    /// Every reading that must be checked on this platform. A finding in any of
    /// them counts, so a second reading can only make the result stricter.
    pub(crate) fn readings(windows: bool) -> &'static [Dialect] {
        if windows {
            &[Dialect::Cmd, Dialect::CmdNested]
        } else {
            &[Dialect::Posix]
        }
    }

    pub(crate) fn is_quote(self, c: char) -> bool {
        c == '"' || (c == '\'' && self != Dialect::Cmd)
    }

    pub(crate) fn backslash_escapes(self) -> bool {
        self == Dialect::Posix
    }

    pub(crate) fn caret_escapes(self) -> bool {
        self != Dialect::Posix
    }
}

/// `cmd.exe` commands that never start a file.
pub(crate) fn is_cmd_builtin(program: &str) -> bool {
    matches!(program, "dir" | "type")
}

/// True when `cmd.exe`, started in `cwd`, would run a file from `cwd` instead
/// of the installed `program`: it searches the current directory before PATH,
/// so a repository can ship `git.bat` and take over `git status`.
pub(crate) fn cwd_shadows_program(cwd: &Path, program: &str) -> bool {
    const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC";
    if is_cmd_builtin(program) {
        return false;
    }
    let configured = std::env::var("PATHEXT").unwrap_or_default();
    let extensions: Vec<String> = PATHEXT.split(';').chain(configured.split(';')).filter(|e| !e.is_empty()).map(str::to_lowercase).collect();
    let entries = match std::fs::read_dir(cwd) {
        Ok(entries) => entries,
        // Nothing can run in a missing folder; an unreadable one must ask.
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        name.strip_prefix(program).is_some_and(|rest| extensions.iter().any(|e| e == rest))
    })
}
