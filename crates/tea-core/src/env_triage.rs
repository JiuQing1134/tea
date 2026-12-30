//! Deterministic environment-failure triage for tool results.
//!
//! When a tool's preview shows a known environment breakage (a missing Rust
//! std target/linker, a missing C/C++ compiler, cmake or make, a missing
//! Python module or interpreter, a missing Node.js dependency/toolchain, or a
//! command that does not exist), the kernel appends a short `[env hint]` line
//! to the result. The model sees the hint in the same step and can install the
//! missing piece with the ecosystem's official tooling instead of hand-writing
//! config files or browsing install directories.
//!
//! Detection is purely pattern-based on the tool output and never reads
//! environment-variable values. The only probe is `rustup toolchain list`,
//! cached for the lifetime of the process and run only when a Rust rule
//! matched.

use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Target upper bound for a single hint; long toolchain lists are elided.
const HINT_BUDGET_CHARS: usize = 600;

/// Leading marker of every hint, also used to make hint insertion idempotent.
pub const ENV_HINT_MARKER: &str = "[env hint]";

const HINT_PREFIX: &str = "[env hint] ";

/// Short reminder appended to every actionable hint. It deliberately comes
/// last so the model reads the official commands first.
const REMINDER: &str = " (Prefer the official installer; do not hand-browse install directories or hand-write config.)";

/// Maximum number of body characters before the reminder is appended.
const HINT_BODY_BUDGET: usize = HINT_BUDGET_CHARS - HINT_PREFIX.len() - REMINDER.len();

const C_CPP_INSTALL_HINT: &str = "C/C++ compiler or dev headers missing. Official install: Linux sudo apt-get install build-essential (or dnf group install 'Development Tools'); macOS xcode-select --install; Windows MSVC Build Tools (winget install Microsoft.VisualStudio.2022.BuildTools, C++ workload) or MinGW/MSYS2 (winget install MSYS2.MSYS2) or LLVM (winget install LLVM.LLVM). For a specific header/lib (foo.h / -lfoo): apt install libfoo-dev, brew install foo, vcpkg install foo, or pacman -S mingw-w64-ucrt-x86_64-foo.";

const CMAKE_HINT: &str =
    "cmake is missing. Official install: winget install Kitware.CMake, brew install cmake, apt-get install cmake, or python -m pip install cmake.";

const MAKE_HINT: &str =
    "make is missing. Official install: Linux build-essential, macOS xcode-select --install, Windows MSYS2 (pacman -S make) or winget install GnuWin32.Make.";

const PYTEST_HINT: &str = "pytest is missing. Official fix: python -m pip install pytest, then run python -m pytest.";

const PYTHON_MISSING_HINT: &str =
    "Python is missing. Install Python from python.org or your package manager: winget install Python.Python.3.12, brew install python, apt-get install python3; on Windows try the py launcher.";

const PYTHON_EXTERNALLY_MANAGED_HINT: &str =
    "This Python is PEP 668 externally managed: use a virtualenv (python -m venv .venv, activate it, then pip install ...) or pipx for CLI tools.";

const NODE_MODULE_HINT: &str = "Node dependencies are missing. Official install: npm install (or npm ci / pnpm install / yarn using the project's lockfile); for a missing dev tool (typescript, tsx, eslint, jest, vitest, vite) run npm install -D <tool> or npx <tool>.";

const NODE_MISSING_HINT: &str = "Node.js is missing. Official fix: Install Node.js LTS from nodejs.org or: winget install OpenJS.NodeJS.LTS (Windows), brew install node (macOS), apt-get install nodejs npm (Linux), or nvm.";

const NODE_PM_INSTALL_HINT: &str = "Install Node.js LTS from nodejs.org or: winget install OpenJS.NodeJS.LTS (Windows), brew install node (macOS), apt-get install nodejs npm (Linux), or nvm.";

const GENERIC_HINT: &str = "Command not found. Use official package manager: Windows winget install <id> (winget search <tool>) or choco/scoop; macOS brew install <tool>; Linux apt-get install <tool> / dnf install / pacman -S; language toolchains: python -m pip install <pkg>, npm install -g <pkg>, cargo install <bin>, go install <pkg>@latest. Prefer the official installer over hand-writing config; if it needs network/admin, tell the user the exact command. Call workspace_dependencies to see what is already installed.";

const HEADER_MARKERS: &[&str] = &[".h:", "iostream", "vector:", "stdio.h", "stdlib.h", "bits/stdc++.h"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RustIssue {
    MissingStd,
    MissingLinker,
    RustupNoDefault,
    MissingCargoSubcommand,
    MissingCargoPackage,
}

/// Rule table: ecosystems are tried in this order and generic
/// command-not-found is deliberately last so ecosystem hints take priority.
struct Rule {
    matches: fn(&str) -> bool,
    build: fn(&str, &str, &[String]) -> Option<String>,
}

const RULES: &[Rule] = &[
    Rule { matches: rust_matches, build: rust_hint },
    Rule { matches: cpp_matches, build: c_cpp_hint },
    Rule { matches: python_matches, build: python_hint },
    Rule { matches: node_matches, build: node_hint },
    Rule { matches: generic_matches, build: generic_hint },
];

/// Triage a tool result preview, probing the real (cached) rustup toolchains
/// only when a Rust pattern matched.
///
/// Returns a hint starting with `"[env hint] "` (no leading newline; the
/// caller appends it), or `None` when the preview is benign or already
/// carries a hint.
pub fn triage_tool_failure(tool: &str, preview: &str) -> Option<String> {
    let _ = tool;
    if preview.contains(ENV_HINT_MARKER) {
        return None;
    }
    let lower = preview.to_ascii_lowercase();
    let toolchains = if rust_matches(&lower) { installed_rust_toolchains() } else { Vec::new() };
    evaluate_rules(&lower, preview, &toolchains)
}

/// Pure, testable core of [`triage_tool_failure`] with an injected list of
/// installed rustup toolchains, so unit tests need no `rustup` on the machine.
///
/// `tool` is accepted for callers and future tool-specific heuristics; the
/// current heuristics are driven entirely by the result preview.
pub fn triage_with(tool: &str, preview: &str, toolchains: &[String]) -> Option<String> {
    let _ = tool;
    if preview.contains(ENV_HINT_MARKER) {
        return None;
    }
    let lower = preview.to_ascii_lowercase();
    evaluate_rules(&lower, preview, toolchains)
}

fn evaluate_rules(lower: &str, preview: &str, toolchains: &[String]) -> Option<String> {
    for rule in RULES {
        if (rule.matches)(lower) {
            if let Some(hint) = (rule.build)(lower, preview, toolchains) {
                return Some(hint);
            }
        }
    }
    None
}

/// Append the marker and the reminder, truncating the body gracefully if it
/// would exceed the hint budget.
fn finalize(body: &str) -> String {
    let body = body.trim_end();
    if body.chars().count() <= HINT_BODY_BUDGET {
        return format!("{HINT_PREFIX}{body}{REMINDER}");
    }
    let mut truncated: String = body.chars().take(HINT_BODY_BUDGET.saturating_sub(3)).collect();
    while truncated.ends_with(' ') {
        truncated.pop();
    }
    truncated.push_str("...");
    format!("{HINT_PREFIX}{truncated}{REMINDER}")
}

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

fn rust_matches(lower: &str) -> bool {
    classify_rust(lower).is_some()
}

fn classify_rust(lower: &str) -> Option<RustIssue> {
    let std_missing = lower.contains("can't find crate for `std`")
        || lower.contains("can't find crate for std")
        || (lower.contains("e0463") && lower.contains("target may not be installed"));
    if std_missing {
        return Some(RustIssue::MissingStd);
    }
    if linker_missing(lower) {
        return Some(RustIssue::MissingLinker);
    }
    if rustup_no_default(lower) {
        return Some(RustIssue::RustupNoDefault);
    }
    if cargo_subcommand_missing(lower) {
        return Some(RustIssue::MissingCargoSubcommand);
    }
    if lower.contains("no matching package named") {
        return Some(RustIssue::MissingCargoPackage);
    }
    None
}

fn linker_missing(lower: &str) -> bool {
    lower.contains("linker `link.exe` not found")
        || lower.contains("linker 'link.exe' not found")
        || (lower.contains("link.exe") && lower.contains("not found") && (lower.contains("linker") || lower.contains("rustc")))
}

fn rustup_no_default(lower: &str) -> bool {
    lower.contains("rustup could not choose a version of")
        || lower.contains("no default toolchain configured")
        || lower.contains("no override and no default toolchain")
}

fn cargo_subcommand_missing(lower: &str) -> bool {
    lower.contains("no such command:") && (lower.contains("cargo") || lower.contains("error: no such command:"))
}

fn rust_hint(lower: &str, preview: &str, toolchains: &[String]) -> Option<String> {
    let issue = classify_rust(lower)?;
    let names = normalized_toolchains(toolchains);
    let body = match issue {
        RustIssue::MissingStd => rust_std_hint(preview, &names),
        RustIssue::MissingLinker => rust_linker_hint(&names),
        RustIssue::RustupNoDefault => rustup_no_default_hint(&names),
        RustIssue::MissingCargoSubcommand => cargo_subcommand_hint(preview, lower),
        RustIssue::MissingCargoPackage => cargo_package_hint(preview, lower),
    };
    Some(finalize(&body))
}

/// First toolchain name whose lowercase contains `-gnu`.
fn pick_gnu(names: &[String]) -> Option<&str> {
    names.iter().find(|name| name.to_ascii_lowercase().contains("-gnu")).map(String::as_str)
}

fn rust_std_hint(preview: &str, names: &[String]) -> String {
    let target = extract_rust_target(preview).unwrap_or_else(|| "<target-triple>".to_string());
    let mut body = format!(
        "Rust toolchain problem: std target/component missing for {target}. Official fix: rustup target add {target} (or rustup component add rust-std). Linker: Windows MSVC Build Tools (winget install Microsoft.VisualStudio.2022.BuildTools, C++ workload); Linux build-essential/clang; macOS xcode-select --install."
    );
    if let Some(alt) = pick_gnu(names) {
        body.push_str(&format!(" Fallback: installed GNU toolchain: rust-toolchain.toml [toolchain] channel = \"{alt}\" or RUSTUP_TOOLCHAIN={alt}."));
    } else if names.is_empty() {
        body.push_str(" No rustup toolchains reported (rustup toolchain list); install one with rustup toolchain install stable (or stable-gnu on Windows).");
    } else {
        let lead = " Installed toolchains: ";
        let tail = "; install a complete one with rustup toolchain install stable (or stable-gnu on Windows).";
        let reserved = body.chars().count() + lead.chars().count() + tail.chars().count();
        let list_budget = HINT_BODY_BUDGET.saturating_sub(reserved).max(16);
        body.push_str(lead);
        body.push_str(&format_toolchain_list(names, list_budget));
        body.push_str(tail);
    }
    body
}

fn rust_linker_hint(names: &[String]) -> String {
    let base = "Rust: linker `link.exe` not found. Official fix: install MSVC Build Tools with the C++ workload: winget install Microsoft.VisualStudio.2022.BuildTools (or VS Build Tools installer, \"Desktop development with C++\"). Linux: build-essential/gcc/clang; macOS: xcode-select --install.";
    if let Some(alt) = pick_gnu(names) {
        format!("{base} Fallback: installed GNU toolchain: rust-toolchain.toml [toolchain] channel = \"{alt}\" or RUSTUP_TOOLCHAIN={alt}.")
    } else {
        format!(
            "{base} Fallback (Windows): rustup toolchain install stable-x86_64-pc-windows-gnu, then pin via rust-toolchain.toml [toolchain] channel = \"stable-x86_64-pc-windows-gnu\" or RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-gnu."
        )
    }
}

fn rustup_no_default_hint(names: &[String]) -> String {
    let mut body = String::from(
        "Rust: rustup has no default toolchain. Official fix: rustup default stable (or rustup toolchain install <name> && rustup default <name>).",
    );
    if !names.is_empty() {
        let lead = " Installed toolchains: ";
        let reserved = body.chars().count() + lead.chars().count() + 1;
        let list_budget = HINT_BODY_BUDGET.saturating_sub(reserved);
        body.push_str(lead);
        body.push_str(&format_toolchain_list(names, list_budget));
        body.push('.');
    }
    body
}

fn cargo_subcommand_hint(preview: &str, lower: &str) -> String {
    let name = extract_token_after(preview, lower, "no such command:", |c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    match name.as_deref() {
        Some("fmt") => "Cargo subcommand fmt is missing. Official fix: rustup component add rustfmt (or cargo install cargo-fmt).".to_string(),
        Some("clippy") => "Cargo subcommand clippy is missing. Official fix: rustup component add clippy (or cargo install cargo-clippy).".to_string(),
        Some(name) => {
            format!("Cargo subcommand {name} is missing. Official fix: cargo install cargo-{name} (or rustup component add rustfmt/clippy for fmt/clippy).")
        }
        None => "Cargo subcommand is missing. Official fix: cargo install cargo-<name> (or rustup component add rustfmt/clippy for fmt/clippy).".to_string(),
    }
}

fn cargo_package_hint(preview: &str, lower: &str) -> String {
    let name = extract_token_after(preview, lower, "no matching package named", |c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    match name {
        Some(name) => format!(
            "Cargo package {name} was not found. Official fix: cargo add {name} (or add it to Cargo.toml). Check the registry, network, and lockfile (Cargo.lock)."
        ),
        None => "Cargo package was not found. Official fix: cargo add <name> (or add it to Cargo.toml). Check the registry, network, and lockfile (Cargo.lock)."
            .to_string(),
    }
}

/// Extract the target triple from the `the \`<T>\` target may not be installed`
/// note if present; otherwise find any token containing `-pc-windows-` or
/// `-unknown-`.
fn extract_rust_target(preview: &str) -> Option<String> {
    let lower = preview.to_ascii_lowercase();
    if let Some(idx) = lower.find("target may not be installed") {
        if let Some(before) = preview.get(..idx) {
            let before = before.trim_end();
            if let Some(stripped) = before.strip_suffix('`') {
                if let Some(open) = stripped.rfind('`') {
                    let candidate = stripped[open + 1..].trim();
                    if !candidate.is_empty() && candidate.contains('-') && !candidate.chars().any(char::is_whitespace) {
                        return Some(candidate.to_string());
                    }
                }
            }
        }
    }
    preview
        .split(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ')' | ',' | ';' | ':' | '[' | ']'))
        .map(|token| token.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))))
        .find(|token| {
            let lower = token.to_ascii_lowercase();
            lower.contains("-pc-windows-") || lower.contains("-unknown-")
        })
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// C / C++
// ---------------------------------------------------------------------------

fn cpp_matches(lower: &str) -> bool {
    missing_compiler_or_headers(lower) || cmake_missing(lower) || make_missing(lower) || lower.contains("cannot find -l")
}

fn missing_compiler_or_headers(lower: &str) -> bool {
    let compiler_missing = [
        "gcc: command not found",
        "g++: command not found",
        "cc: command not found",
        "clang: command not found",
        "clang++: command not found",
        "'gcc' is not recognized",
        "'g++' is not recognized",
        "'cl' is not recognized",
        "'clang' is not recognized",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern));
    compiler_missing || missing_std_header(lower)
}

fn missing_std_header(lower: &str) -> bool {
    lower
        .lines()
        .any(|line| line.contains("fatal error:") && line.contains("no such file or directory") && HEADER_MARKERS.iter().any(|marker| line.contains(marker)))
}

fn cmake_missing(lower: &str) -> bool {
    lower.contains("cmake: command not found") || lower.contains("'cmake' is not recognized")
}

fn make_missing(lower: &str) -> bool {
    lower.contains("make: command not found") || lower.contains("'make' is not recognized")
}

fn c_cpp_hint(lower: &str, preview: &str, _toolchains: &[String]) -> Option<String> {
    if missing_compiler_or_headers(lower) {
        return Some(finalize(C_CPP_INSTALL_HINT));
    }
    if cmake_missing(lower) {
        return Some(finalize(CMAKE_HINT));
    }
    if make_missing(lower) {
        return Some(finalize(MAKE_HINT));
    }
    if lower.contains("cannot find -l") {
        let lib = extract_token_after(preview, lower, "cannot find -l", |c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
            .unwrap_or_else(|| "<X>".to_string());
        return Some(finalize(&format!(
            "Linker cannot find library lib{lib}. Official install: apt-get install lib{lib}-dev, brew install {lib}, vcpkg install {lib}, or pacman -S mingw-w64-ucrt-x86_64-{lib} (then re-run)."
        )));
    }
    None
}

// ---------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------

fn python_module_missing(lower: &str) -> bool {
    lower.contains("modulenotfounderror: no module named") || lower.contains("importerror: no module named")
}

fn pytest_missing(lower: &str) -> bool {
    lower.contains("pytest: command not found") || lower.contains("pytest: not recognized") || lower.contains("'pytest' is not recognized")
}

fn python_missing(lower: &str) -> bool {
    lower.contains("python: command not found")
        || lower.contains("python3: command not found")
        || lower.contains("'python' is not recognized")
        || lower.contains("'python3' is not recognized")
        || lower.contains("'py' is not recognized")
}

fn externally_managed(lower: &str) -> bool {
    lower.contains("externally-managed-environment") || lower.contains("externally managed environment")
}

fn python_matches(lower: &str) -> bool {
    python_module_missing(lower) || pytest_missing(lower) || python_missing(lower) || externally_managed(lower)
}

fn python_hint(lower: &str, preview: &str, _toolchains: &[String]) -> Option<String> {
    if python_module_missing(lower) {
        let module = extract_token_after(preview, lower, "no module named", |c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            .unwrap_or_else(|| "<module>".to_string());
        if module == "pip" {
            return Some(finalize("Python module pip is missing. Official fix: python -m ensurepip --upgrade."));
        }
        let pkg = pip_package_for(&module);
        return Some(finalize(&format!(
            "Python module {module} is missing. Official install: python -m pip install {pkg} (or pip install -r requirements.txt if the project has one; make sure the project venv is active). For pytest: python -m pip install pytest then run python -m pytest."
        )));
    }
    if pytest_missing(lower) {
        return Some(finalize(PYTEST_HINT));
    }
    if python_missing(lower) {
        return Some(finalize(PYTHON_MISSING_HINT));
    }
    if externally_managed(lower) {
        return Some(finalize(PYTHON_EXTERNALLY_MANAGED_HINT));
    }
    None
}

/// Map common Python import names to their PyPI distribution names.
fn pip_package_for(module: &str) -> String {
    let top = module.split('.').next().unwrap_or(module);
    let mapped = match top {
        "yaml" => "PyYAML",
        "cv2" => "opencv-python",
        "PIL" => "Pillow",
        "sklearn" => "scikit-learn",
        "bs4" => "beautifulsoup4",
        "dotenv" => "python-dotenv",
        "dateutil" => "python-dateutil",
        "Crypto" => "pycryptodome",
        "serial" => "pyserial",
        "OpenSSL" => "pyOpenSSL",
        "magic" => "python-magic",
        "win32api" | "win32con" => "pywin32",
        "fitz" => "PyMuPDF",
        "docx" => "python-docx",
        "pptx" => "python-pptx",
        "openpyxl" => "openpyxl",
        _ => return module.to_string(),
    };
    mapped.to_string()
}

// ---------------------------------------------------------------------------
// Node / JS / TS
// ---------------------------------------------------------------------------

fn node_module_missing(lower: &str) -> bool {
    lower.contains("cannot find module") || lower.contains("err_module_not_found")
}

fn node_missing(lower: &str) -> bool {
    lower.contains("node: command not found") || lower.contains("'node' is not recognized")
}

fn node_package_manager_missing(lower: &str) -> Option<&'static str> {
    ["npm", "npx", "pnpm"].into_iter().find(|cmd| command_missing(lower, cmd))
}

fn node_matches(lower: &str) -> bool {
    node_module_missing(lower) || node_missing(lower) || node_package_manager_missing(lower).is_some()
}

fn node_hint(lower: &str, _preview: &str, _toolchains: &[String]) -> Option<String> {
    if node_module_missing(lower) {
        return Some(finalize(NODE_MODULE_HINT));
    }
    if node_missing(lower) {
        return Some(finalize(NODE_MISSING_HINT));
    }
    if let Some(pm) = node_package_manager_missing(lower) {
        return Some(finalize(&format!("{pm} is missing (comes with Node.js). Official fix: {NODE_PM_INSTALL_HINT}")));
    }
    None
}

fn command_missing(lower: &str, cmd: &str) -> bool {
    let posix = format!("{cmd}: command not found");
    // Require a command boundary so `pnpm: command not found` does not match `npm`.
    let posix_hit = lower
        .match_indices(&posix)
        .any(|(idx, _)| idx == 0 || !lower[..idx].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')));
    posix_hit || lower.contains(&format!("'{cmd}' is not recognized"))
}

// ---------------------------------------------------------------------------
// Generic command-not-found
// ---------------------------------------------------------------------------

fn generic_matches(lower: &str) -> bool {
    lower.contains("is not recognized as an internal or external command")
        || lower.contains("command not found")
        || lower.contains("not recognized as the name of a cmdlet")
}

fn generic_hint(lower: &str, _preview: &str, _toolchains: &[String]) -> Option<String> {
    if generic_matches(lower) {
        Some(finalize(GENERIC_HINT))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Extract a token after `needle` (found in `lower` at the same byte offset)
/// from the original-case `original`, stripping surrounding whitespace and
/// quotes and keeping characters accepted by `allowed`.
fn extract_token_after(original: &str, lower: &str, needle: &str, allowed: impl Fn(char) -> bool) -> Option<String> {
    let idx = lower.find(needle)?;
    let rest = original.get(idx + needle.len()..)?;
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"'));
    let token: String = rest.chars().take_while(|c| allowed(*c)).collect();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// Installed rustup toolchains (`rustup toolchain list`), cached per process.
/// Any error (rustup missing, non-zero exit, unreadable output) yields an
/// empty list; callers degrade to the generic Rust hint.
fn installed_rust_toolchains() -> Vec<String> {
    static TOOLCHAINS: OnceLock<Vec<String>> = OnceLock::new();
    TOOLCHAINS.get_or_init(|| run_rustup_toolchain_list().as_deref().map(parse_toolchain_list).unwrap_or_default()).clone()
}

fn run_rustup_toolchain_list() -> Option<String> {
    let mut cmd = Command::new("rustup");
    cmd.args(["toolchain", "list"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the probe must never flash a console window.
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Each non-empty line's first whitespace token is the toolchain name; the
/// trailing `(default)` / `(active)` markers are not part of the name.
fn parse_toolchain_list(text: &str) -> Vec<String> {
    text.lines().filter_map(|line| line.split_whitespace().next()).map(str::to_string).collect()
}

/// Normalize injected entries the same way (`"name (default)"` -> `"name"`),
/// dropping empty entries and duplicates while preserving order.
fn normalized_toolchains(toolchains: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for raw in toolchains {
        let Some(name) = raw.split_whitespace().next() else {
            continue;
        };
        if !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Join toolchain names with `", "`, eliding the tail when the list would
/// exceed `max_chars`.
fn format_toolchain_list(names: &[String], max_chars: usize) -> String {
    let mut out = String::new();
    for name in names {
        let extra = name.chars().count() + if out.is_empty() { 0 } else { 2 };
        if !out.is_empty() && out.chars().count() + extra > max_chars {
            out.push_str(", ...");
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(name);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const E0463_PREVIEW: &str = "error[E0463]: can't find crate for `std`\n  |\n  = note: the `x86_64-pc-windows-msvc` target may not be installed\n  = help: consider downloading the target with `rustup target add x86_64-pc-windows-msvc`";
    const GNU_TOOLCHAIN: &str = "1.99.1-x86_64-pc-windows-gnu";
    const MSVC_TOOLCHAIN: &str = "stable-x86_64-pc-windows-msvc";

    fn toolchains(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    fn assert_hint(preview: &str, chains: &[String]) -> String {
        let hint = triage_with("shell", preview, chains).unwrap_or_else(|| panic!("expected a hint for preview: {preview}"));
        assert!(hint.starts_with("[env hint] "), "hint must start with the marker: {hint}");
        assert!(hint.ends_with(REMINDER), "hint must end with the official-installer reminder: {hint}");
        let len = hint.chars().count();
        assert!(len <= HINT_BUDGET_CHARS, "hint too long ({len} chars): {hint}");
        hint
    }

    #[test]
    fn e0463_prefers_installed_gnu_toolchain_and_pins_it() {
        let chains = toolchains(&[MSVC_TOOLCHAIN, GNU_TOOLCHAIN]);
        let hint = assert_hint(E0463_PREVIEW, &chains);
        assert!(hint.contains("Rust toolchain problem"), "{hint}");
        assert!(hint.contains("Official fix: rustup target add x86_64-pc-windows-msvc"), "{hint}");
        assert!(hint.contains("rustup component add rust-std"), "{hint}");
        assert!(hint.contains("winget install Microsoft.VisualStudio.2022.BuildTools"), "{hint}");
        assert!(hint.contains("build-essential"), "{hint}");
        assert!(hint.contains("xcode-select --install"), "{hint}");
        assert!(hint.contains("Fallback"), "{hint}");
        assert!(hint.contains("rust-toolchain.toml"), "{hint}");
        assert!(hint.contains(&format!("[toolchain] channel = \"{GNU_TOOLCHAIN}\"")), "{hint}");
        assert!(hint.contains(&format!("RUSTUP_TOOLCHAIN={GNU_TOOLCHAIN}")), "{hint}");
    }

    #[test]
    fn e0463_without_gnu_reports_installed_and_official_fix() {
        let chains = toolchains(&[MSVC_TOOLCHAIN]);
        let hint = assert_hint(E0463_PREVIEW, &chains);
        assert!(hint.contains("Official fix: rustup target add x86_64-pc-windows-msvc"), "{hint}");
        assert!(hint.contains(&format!("Installed toolchains: {MSVC_TOOLCHAIN}")), "{hint}");
        assert!(hint.contains("rustup toolchain install stable (or stable-gnu on Windows)"), "{hint}");
        assert!(!hint.contains("rust-toolchain.toml"), "must not pin a nonexistent gnu toolchain: {hint}");
        assert!(!hint.contains("Fallback"), "{hint}");
    }

    #[test]
    fn e0463_with_no_toolchains_mentions_rustup_install() {
        let hint = assert_hint(E0463_PREVIEW, &[]);
        assert!(hint.contains("rustup target add x86_64-pc-windows-msvc"), "{hint}");
        assert!(hint.contains("rustup toolchain list"), "{hint}");
        assert!(hint.contains("rustup toolchain install stable"), "{hint}");
        assert!(hint.contains("stable-gnu on Windows"), "{hint}");
    }

    #[test]
    fn e0463_extracts_triple_from_fallback_tokens() {
        let preview = "error[E0463]: can't find crate for `std`\nhelp: add target x86_64-unknown-linux-gnu";
        let hint = assert_hint(preview, &[]);
        assert!(hint.contains("rustup target add x86_64-unknown-linux-gnu"), "{hint}");
        let bare = assert_hint("error[E0463]: can't find crate for `std`\n= note: target may not be installed", &[]);
        assert!(bare.contains("rustup target add <target-triple>"), "{bare}");
    }

    #[test]
    fn linker_missing_prefers_gnu_alt_and_otherwise_installs_gnu() {
        let preview = "error: linker `link.exe` not found\n  |\n  = note: program not found\n  = note: rustc 1.99.1 running on x86_64-pc-windows-gnu";
        let with_alt = assert_hint(preview, &toolchains(&[MSVC_TOOLCHAIN, GNU_TOOLCHAIN]));
        assert!(with_alt.contains("linker `link.exe` not found"), "{with_alt}");
        assert!(with_alt.contains("winget install Microsoft.VisualStudio.2022.BuildTools"), "{with_alt}");
        assert!(with_alt.contains("Desktop development with C++"), "{with_alt}");
        assert!(with_alt.contains("build-essential/gcc/clang"), "{with_alt}");
        assert!(with_alt.contains("xcode-select --install"), "{with_alt}");
        assert!(with_alt.contains(GNU_TOOLCHAIN), "{with_alt}");
        assert!(with_alt.contains(&format!("channel = \"{GNU_TOOLCHAIN}\"")), "{with_alt}");
        assert!(with_alt.contains(&format!("RUSTUP_TOOLCHAIN={GNU_TOOLCHAIN}")), "{with_alt}");
        let without_alt = assert_hint(preview, &toolchains(&[MSVC_TOOLCHAIN]));
        assert!(without_alt.contains("rustup toolchain install stable-x86_64-pc-windows-gnu"), "{without_alt}");
        assert!(without_alt.contains("rust-toolchain.toml"), "{without_alt}");
        assert!(without_alt.contains("RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-gnu"), "{without_alt}");
        // Single-quoted wording and the legacy loose form (rustc + link.exe + not found) match too.
        assert_hint("error: linker 'link.exe' not found", &[]);
        assert_hint("note: rustc failed because link.exe was not found", &[]);
    }

    #[test]
    fn rustup_cannot_choose_toolchain_suggests_default() {
        let chains = toolchains(&[MSVC_TOOLCHAIN, GNU_TOOLCHAIN]);
        let previews = [
            "error: rustup could not choose a version of cargo to run, because one wasn't specified explicitly, and no default is configured.",
            "error: no default toolchain configured",
            "no override and no default toolchain",
        ];
        for preview in previews {
            let hint = assert_hint(preview, &chains);
            assert!(hint.contains("rustup default stable"), "{hint}");
            assert!(hint.contains("rustup toolchain install <name> && rustup default <name>"), "{hint}");
            assert!(hint.contains(&format!("Installed toolchains: {MSVC_TOOLCHAIN}, {GNU_TOOLCHAIN}")), "{hint}");
        }
        let no_list = assert_hint("no override and no default toolchain", &[]);
        assert!(no_list.contains("rustup default stable"), "{no_list}");
        assert!(!no_list.contains("Installed toolchains"), "{no_list}");
    }

    #[test]
    fn cargo_missing_subcommand_suggests_install_or_component() {
        let preview = "error: no such command: `nextest`\n\nhelp: view all installed commands with `cargo --list`\nhelp: find a package named `nextest` with `cargo install --list`";
        let hint = assert_hint(preview, &[]);
        assert!(hint.contains("Cargo subcommand nextest is missing"), "{hint}");
        assert!(hint.contains("cargo install cargo-nextest"), "{hint}");
        let fmt_preview = "error: no such command: `fmt`\nhelp: view all installed commands with `cargo --list`";
        let fmt_hint = assert_hint(fmt_preview, &[]);
        assert!(fmt_hint.contains("rustup component add rustfmt"), "{fmt_hint}");
        assert!(fmt_hint.contains("cargo install cargo-fmt"), "{fmt_hint}");
        let clippy_hint = assert_hint("error: no such command: `clippy`\nhelp: cargo --list", &[]);
        assert!(clippy_hint.contains("rustup component add clippy"), "{clippy_hint}");
    }

    #[test]
    fn cargo_missing_package_suggests_cargo_add() {
        let preview = "error: no matching package named `serde_fake` found\nlocation searched: crates.io index\nrequired by package `demo v0.1.0`";
        let hint = assert_hint(preview, &[]);
        assert!(hint.contains("Cargo package serde_fake was not found"), "{hint}");
        assert!(hint.contains("cargo add serde_fake"), "{hint}");
        assert!(hint.contains("Cargo.toml"), "{hint}");
        assert!(hint.contains("registry"), "{hint}");
        assert!(hint.contains("lockfile"), "{hint}");
    }

    #[test]
    fn compiler_missing_and_std_header_errors_get_cpp_hint() {
        let previews = [
            "gcc: command not found",
            "g++: command not found",
            "cc: command not found",
            "clang: command not found",
            "clang++: command not found",
            "'gcc' is not recognized as an internal or external command",
            "'g++' is not recognized as an internal or external command",
            "'cl' is not recognized as an internal or external command",
            "'clang' is not recognized as an internal or external command",
            "main.c:1:10: fatal error: stdio.h: No such file or directory\n    1 | #include <stdio.h>",
            "main.cpp:1:10: fatal error: iostream: No such file or directory\n    1 | #include <iostream>",
            "main.cpp:1:10: fatal error: vector: No such file or directory\n    1 | #include <vector>",
            "main.cpp:1:10: fatal error: bits/stdc++.h: No such file or directory",
        ];
        for preview in previews {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("C/C++ compiler or dev headers missing"), "{preview} -> {hint}");
            assert!(hint.contains("sudo apt-get install build-essential"), "{hint}");
            assert!(hint.contains("dnf group install 'Development Tools'"), "{hint}");
            assert!(hint.contains("xcode-select --install"), "{hint}");
            assert!(hint.contains("winget install Microsoft.VisualStudio.2022.BuildTools"), "{hint}");
            assert!(hint.contains("winget install MSYS2.MSYS2"), "{hint}");
            assert!(hint.contains("winget install LLVM.LLVM"), "{hint}");
            assert!(hint.contains("pacman -S mingw-w64-ucrt-x86_64-foo"), "{hint}");
        }
    }

    #[test]
    fn cmake_and_make_missing_get_official_install_hints() {
        for preview in ["cmake: command not found", "'cmake' is not recognized as an internal or external command"] {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("cmake is missing"), "{hint}");
            assert!(hint.contains("winget install Kitware.CMake"), "{hint}");
            assert!(hint.contains("brew install cmake"), "{hint}");
            assert!(hint.contains("apt-get install cmake"), "{hint}");
            assert!(hint.contains("python -m pip install cmake"), "{hint}");
        }
        for preview in ["make: command not found", "'make' is not recognized as an internal or external command"] {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("make is missing"), "{hint}");
            assert!(hint.contains("Linux build-essential"), "{hint}");
            assert!(hint.contains("xcode-select --install"), "{hint}");
            assert!(hint.contains("pacman -S make"), "{hint}");
            assert!(hint.contains("winget install GnuWin32.Make"), "{hint}");
        }
    }

    #[test]
    fn linker_cannot_find_library_suggests_dev_package() {
        let preview = "/usr/bin/ld: cannot find -lfoo: No such file or directory\ncollect2: error: ld returned 1 exit status";
        let hint = assert_hint(preview, &[]);
        assert!(hint.contains("Linker cannot find library libfoo"), "{hint}");
        assert!(hint.contains("apt-get install libfoo-dev"), "{hint}");
        assert!(hint.contains("brew install foo"), "{hint}");
        assert!(hint.contains("vcpkg install foo"), "{hint}");
        assert!(hint.contains("pacman -S mingw-w64-ucrt-x86_64-foo"), "{hint}");
        assert!(hint.contains("(then re-run)"), "{hint}");
    }

    #[test]
    fn python_missing_module_maps_imports_to_pip_packages() {
        let mappings = [
            ("yaml", "PyYAML"),
            ("cv2", "opencv-python"),
            ("PIL", "Pillow"),
            ("PIL.Image", "Pillow"),
            ("sklearn", "scikit-learn"),
            ("bs4", "beautifulsoup4"),
            ("dotenv", "python-dotenv"),
            ("dateutil", "python-dateutil"),
            ("Crypto", "pycryptodome"),
            ("serial", "pyserial"),
            ("OpenSSL", "pyOpenSSL"),
            ("magic", "python-magic"),
            ("win32api", "pywin32"),
            ("win32con", "pywin32"),
            ("fitz", "PyMuPDF"),
            ("docx", "python-docx"),
            ("pptx", "python-pptx"),
            ("openpyxl", "openpyxl"),
        ];
        for (module, pkg) in mappings {
            let preview = format!("ModuleNotFoundError: No module named '{module}'");
            let hint = assert_hint(&preview, &[]);
            assert!(hint.contains(&format!("Python module {module} is missing")), "{module}: {hint}");
            assert!(hint.contains(&format!("python -m pip install {pkg}")), "{module}: {hint}");
            assert!(hint.contains("requirements.txt"), "{hint}");
            assert!(hint.contains("venv"), "{hint}");
        }
        let unknown = assert_hint("ModuleNotFoundError: No module named 'foo_bar'", &[]);
        assert!(unknown.contains("Python module foo_bar is missing"), "{unknown}");
        assert!(unknown.contains("python -m pip install foo_bar"), "{unknown}");
        let importerr = assert_hint("ImportError: No module named yaml", &[]);
        assert!(importerr.contains("python -m pip install PyYAML"), "{importerr}");
        let pytest_module = assert_hint("ModuleNotFoundError: No module named 'pytest'", &[]);
        assert!(pytest_module.contains("python -m pip install pytest"), "{pytest_module}");
        assert!(pytest_module.contains("python -m pytest"), "{pytest_module}");
        let pip_module = assert_hint("ModuleNotFoundError: No module named 'pip'", &[]);
        assert!(pip_module.contains("python -m ensurepip --upgrade"), "{pip_module}");
        assert!(!pip_module.contains("python -m pip install"), "{pip_module}");
    }

    #[test]
    fn pytest_command_missing_suggests_pip_install() {
        for preview in ["bash: pytest: command not found", "'pytest' is not recognized as an internal or external command"] {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("pytest is missing"), "{hint}");
            assert!(hint.contains("python -m pip install pytest"), "{hint}");
            assert!(hint.contains("python -m pytest"), "{hint}");
        }
    }

    #[test]
    fn python_missing_and_externally_managed_hints() {
        for preview in [
            "python: command not found",
            "python3: command not found",
            "'python' is not recognized as an internal or external command",
            "'py' is not recognized as an internal or external command",
        ] {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("Python is missing"), "{hint}");
            assert!(hint.contains("Install Python from python.org"), "{hint}");
            assert!(hint.contains("winget install Python.Python.3.12"), "{hint}");
            assert!(hint.contains("brew install python"), "{hint}");
            assert!(hint.contains("apt-get install python3"), "{hint}");
            assert!(hint.contains("py launcher"), "{hint}");
        }
        let managed = assert_hint("error: externally-managed-environment\n× This environment is externally managed", &[]);
        assert!(managed.contains("PEP 668"), "{managed}");
        assert!(managed.contains("python -m venv .venv"), "{managed}");
        assert!(managed.contains("pipx"), "{managed}");
    }

    #[test]
    fn node_cannot_find_module_and_missing_node_hints() {
        let module = assert_hint("Error: Cannot find module 'lodash'\nRequire stack:\n- /app/index.js", &[]);
        assert!(module.contains("Node dependencies are missing"), "{module}");
        assert!(module.contains("npm install"), "{module}");
        assert!(module.contains("npm ci"), "{module}");
        assert!(module.contains("pnpm install"), "{module}");
        assert!(module.contains("yarn"), "{module}");
        assert!(module.contains("npm install -D <tool>"), "{module}");
        assert!(module.contains("npx <tool>"), "{module}");
        let esm = assert_hint("Error [ERR_MODULE_NOT_FOUND]: Cannot find package 'zod' imported from /app/index.js", &[]);
        assert!(esm.contains("Node dependencies are missing"), "{esm}");

        for preview in ["node: command not found", "'node' is not recognized as an internal or external command"] {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("Node.js is missing"), "{hint}");
            assert!(hint.contains("Install Node.js LTS from nodejs.org"), "{hint}");
            assert!(hint.contains("winget install OpenJS.NodeJS.LTS"), "{hint}");
            assert!(hint.contains("brew install node"), "{hint}");
            assert!(hint.contains("apt-get install nodejs npm"), "{hint}");
            assert!(hint.contains("nvm"), "{hint}");
        }
        for (pm, preview) in
            [("npm", "npm: command not found"), ("npx", "'npx' is not recognized as an internal or external command"), ("pnpm", "pnpm: command not found")]
        {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains(&format!("{pm} is missing (comes with Node.js)")), "{pm}: {hint}");
            assert!(hint.contains("winget install OpenJS.NodeJS.LTS"), "{pm}: {hint}");
        }
    }

    #[test]
    fn generic_command_not_found_hint_covers_package_managers() {
        for preview in [
            "'cargo' is not recognized as an internal or external command,\noperable program or batch file.",
            "sh: 1: foo: command not found",
            "foo : The term 'foo' is not recognized as the name of a cmdlet, function, script file, or operable program.",
        ] {
            let hint = assert_hint(preview, &[]);
            assert!(hint.contains("Command not found"), "{hint}");
            assert!(hint.contains("official package manager"), "{hint}");
            assert!(hint.contains("winget install <id>"), "{hint}");
            assert!(hint.contains("winget search <tool>"), "{hint}");
            assert!(hint.contains("choco/scoop"), "{hint}");
            assert!(hint.contains("brew install <tool>"), "{hint}");
            assert!(hint.contains("apt-get install <tool>"), "{hint}");
            assert!(hint.contains("dnf install"), "{hint}");
            assert!(hint.contains("pacman -S"), "{hint}");
            assert!(hint.contains("language toolchains"), "{hint}");
            assert!(hint.contains("python -m pip install <pkg>"), "{hint}");
            assert!(hint.contains("npm install -g <pkg>"), "{hint}");
            assert!(hint.contains("cargo install <bin>"), "{hint}");
            assert!(hint.contains("go install <pkg>@latest"), "{hint}");
            assert!(hint.contains("Prefer the official installer over hand-writing config"), "{hint}");
            assert!(hint.contains("network/admin"), "{hint}");
            assert!(hint.contains("exact command"), "{hint}");
            assert!(hint.contains("already installed"), "{hint}");
            assert!(hint.contains("workspace_dependencies"), "{hint}");
        }
    }

    #[test]
    fn ecosystem_rules_take_priority_over_generic_command_not_found() {
        let rust_preview = "error[E0463]: can't find crate for `std`\nsh: cargo: command not found";
        let rust_hint = assert_hint(rust_preview, &toolchains(&[GNU_TOOLCHAIN]));
        assert!(rust_hint.contains("Rust toolchain problem"), "{rust_hint}");
        assert!(!rust_hint.contains("official package manager"), "{rust_hint}");
        let c_hint = assert_hint("gcc: command not found", &[]);
        assert!(c_hint.contains("C/C++ compiler"), "{c_hint}");
        let py_hint = assert_hint("python: command not found", &[]);
        assert!(py_hint.contains("Python is missing"), "{py_hint}");
        let pytest_hint = assert_hint("pytest: command not found", &[]);
        assert!(pytest_hint.contains("pytest is missing"), "{pytest_hint}");
        let node_hint = assert_hint("'node' is not recognized as an internal or external command", &[]);
        assert!(node_hint.contains("Node.js is missing"), "{node_hint}");
        let npm_hint = assert_hint("npm: command not found", &[]);
        assert!(npm_hint.contains("npm is missing"), "{npm_hint}");
    }

    #[test]
    fn benign_preview_returns_none() {
        for preview in ["all tests passed", "", "error[E0308]: mismatched types\n  = note: expected `i32`, found `&str`", "FAILED: 1 passed; 1 failed"] {
            assert_eq!(triage_with("shell", preview, &[]), None, "{preview}");
            assert_eq!(triage_with("shell", preview, &toolchains(&[GNU_TOOLCHAIN])), None, "{preview}");
            assert_eq!(triage_tool_failure("shell", preview), None, "{preview}");
        }
    }

    #[test]
    fn existing_env_hint_is_not_duplicated() {
        let rust_preview = format!("{E0463_PREVIEW}\n[env hint] already explained");
        let chains = toolchains(&[MSVC_TOOLCHAIN, GNU_TOOLCHAIN]);
        assert_eq!(triage_with("shell", &rust_preview, &chains), None);
        assert_eq!(triage_with("shell", "gcc: command not found\n[env hint] already here", &[]), None);
        assert_eq!(triage_tool_failure("shell", &rust_preview), None);
        assert_eq!(triage_tool_failure("shell", "[env hint] already there"), None);
    }

    #[test]
    fn toolchain_list_parsing_strips_markers_and_blank_lines() {
        let raw = "stable-x86_64-pc-windows-msvc (default)\n1.99.1-x86_64-pc-windows-gnu (active)\n\n";
        assert_eq!(parse_toolchain_list(raw), toolchains(&[MSVC_TOOLCHAIN, GNU_TOOLCHAIN]));
        assert!(parse_toolchain_list("").is_empty());
        assert!(parse_toolchain_list("   \n\t\n").is_empty());
    }

    #[test]
    fn raw_toolchain_entries_are_normalized_and_hint_is_deterministic() {
        let chains = toolchains(&["stable-x86_64-pc-windows-msvc (default)", "1.99.1-x86_64-pc-windows-gnu (active)"]);
        let first = assert_hint(E0463_PREVIEW, &chains);
        let second = assert_hint(E0463_PREVIEW, &chains);
        assert_eq!(first, second);
        assert!(first.contains(&format!("channel = \"{GNU_TOOLCHAIN}\"")), "{first}");
        assert!(first.contains(&format!("RUSTUP_TOOLCHAIN={GNU_TOOLCHAIN}")), "{first}");
        assert!(!first.contains("(active)"), "{first}");
        assert!(!first.contains("(default)"), "{first}");
    }

    #[test]
    fn long_toolchain_lists_and_names_are_elided_within_budget() {
        let chains = toolchains(&[
            "stable-x86_64-pc-windows-msvc",
            "nightly-x86_64-pc-windows-msvc",
            "beta-x86_64-pc-windows-msvc",
            "very-long-custom-toolchain-name-for-testing-elision-x86_64-unknown-linux-musl",
        ]);
        let hint = assert_hint(E0463_PREVIEW, &chains);
        assert!(hint.contains("Installed toolchains:"), "{hint}");
        assert!(hint.contains("..."), "{hint}");
        let huge = vec!["x".repeat(400)];
        let truncated = assert_hint(E0463_PREVIEW, &huge);
        assert!(truncated.contains("..."), "{truncated}");
    }

    #[test]
    fn public_entry_point_emits_hint_with_or_without_rustup() {
        let hint = triage_tool_failure("shell", E0463_PREVIEW).expect("rust hint");
        assert!(hint.starts_with("[env hint] "), "{hint}");
        assert!(hint.contains("Rust toolchain problem"), "{hint}");
        assert!(hint.chars().count() <= HINT_BUDGET_CHARS, "{hint}");
        assert_eq!(triage_tool_failure("shell", "all tests passed"), None);
        assert_eq!(triage_tool_failure("shell", "[env hint] already there"), None);
        let py = triage_tool_failure("shell", "ModuleNotFoundError: No module named 'yaml'").expect("python hint");
        assert!(py.contains("python -m pip install PyYAML"), "{py}");
    }
}
