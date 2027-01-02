//! Which part of its own environment Tea passes on to the programs it starts.

use std::ffi::OsStr;
use std::process::Command;

/// Environment variables passed through to shell commands, hooks, language
/// servers and debuggers (allowlist). Anything else — API keys, tokens,
/// credentials, custom secrets — is dropped so that none of them can read
/// provider keys from the harness environment.
///
/// Besides the basic process/locale variables this deliberately carries the
/// non-secret network plumbing needed behind corporate proxies and private
/// package indexes: proxy URLs (both cases — tools disagree on spelling and
/// Unix env vars are case-sensitive), CA-bundle paths, and index URLs.
/// Credential-bearing names (`*_API_KEY`, `*_TOKEN`, `*_AUTH_TOKEN`,
/// `*_SECRET`, `*_PASSWORD`, …) must never be added here.
pub const ALLOWLIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "TMPDIR",
    "SystemRoot",
    "windir",
    "ComSpec",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "CARGO_TARGET_DIR",
    // Corporate proxy configuration (upper- and lowercase spellings).
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    // Custom / corporate CA bundles.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    // Private package indexes / trusted hosts (URLs and host names only).
    "PIP_INDEX_URL",
    "PIP_EXTRA_INDEX_URL",
    "PIP_TRUSTED_HOST",
    "PIP_CERT",
    "UV_INDEX_URL",
    // Git transport and commit identity. These point at programs or plain
    // identity strings; never GIT_ASKPASS-style secrets (tokens live in
    // credential helpers, which are not passed through).
    "GIT_SSL_CAINFO",
    "GIT_PROXY_COMMAND",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// Whether `key` is on the allowlist. Windows environment variable names are
/// case-insensitive, POSIX ones are not.
pub fn is_allowed(key: &str) -> bool {
    ALLOWLIST.iter().any(|a| if cfg!(windows) { a.eq_ignore_ascii_case(key) } else { *a == key })
}

/// The allowlisted variables among `vars`.
pub fn filtered<K: AsRef<OsStr>, V>(vars: impl IntoIterator<Item = (K, V)>) -> Vec<(K, V)> {
    vars.into_iter().filter(|(k, _)| k.as_ref().to_str().is_some_and(is_allowed)).collect()
}

/// Start `cmd` with the allowlisted part of the current environment only.
pub fn restrict(cmd: &mut Command) {
    cmd.env_clear().envs(filtered(std::env::vars_os()));
}
