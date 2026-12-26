//! Language-server diagnostics provider for the kernel (Phase 2).
//!
//! `LspDiagnostics` owns a lazily spawned diagnostics-only language server
//! (`rust-analyzer` / `pyright` / `clangd`), keeps opened documents updated via
//! `didOpen`/`didChange`, and collects `publishDiagnostics` notifications with
//! bounded waits. Every failure mode (missing binary, crash, timeout) degrades
//! to `available: false` with a human-readable note — it never blocks a turn.

use crate::client::{detect_lsp_specs, LspClient, LspSpec};
use crate::protocol::{path_to_uri, uri_to_path, Diagnostic};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tessera_protocol::{
    severity_label, DiagnosticsProvider, DiagnosticsReport, FileDiagnostic,
};

/// Bounded waits for one diagnostics pass (milliseconds).
#[derive(Debug, Clone, Copy)]
pub struct LspTiming {
    /// Maximum wait for the first `publishDiagnostics` covering a target file.
    pub first_ms: u64,
    /// Settle window: stop once this long passes after the last target publish.
    pub quiet_ms: u64,
    /// Hard cap for a single `diagnose()` call.
    pub total_ms: u64,
    /// Settle window while only *empty* batches have arrived for the target
    /// files. Real servers (e.g. rust-analyzer) publish an empty clearing
    /// batch right after `didOpen` while the project is still indexing, then
    /// publish the real diagnostics seconds later; waiting `quiet_ms` after the
    /// empty batch would settle too early.
    pub empty_quiet_ms: u64,
}

impl Default for LspTiming {
    fn default() -> Self {
        // Language servers can be slow on a cold index; still strictly bounded.
        Self { first_ms: 8000, quiet_ms: 500, total_ms: 12000, empty_quiet_ms: 4000 }
    }
}

struct Session {
    client: LspClient,
    /// uri -> last document version sent to the server.
    versions: HashMap<String, i64>,
}

/// Diagnostics provider backed by an external language server.
pub struct LspDiagnostics {
    root: PathBuf,
    spec: LspSpec,
    timing: LspTiming,
    state: tokio::sync::Mutex<Option<Session>>,
}

/// `std::process::Command` for `spec.command` + `args`, handling Windows
/// `.cmd`/`.bat` shims (npm-installed servers such as pyright-langserver) by
/// wrapping them in `cmd /C`.
fn probe_command(spec: &crate::LspSpec) -> std::process::Command {
    #[cfg(windows)]
    {
        if let Some(path) = tessera_runner::find_on_path(&spec.command) {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("cmd") | Some("bat")) {
                use std::os::windows::process::CommandExt;
                let mut line = format!("\"{}\"", path.display());
                for a in &spec.args {
                    line.push(' ');
                    let safe = !a.is_empty()
                        && a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | '@' | '+' | ','));
                    if safe {
                        line.push_str(a);
                    } else {
                        line.push('"');
                        line.push_str(&a.replace('"', "\\\""));
                        line.push('"');
                    }
                }
                let mut c = std::process::Command::new("cmd");
                c.raw_arg("/C");
                c.raw_arg(line);
                return c;
            }
        }
        let mut c = std::process::Command::new(&spec.command);
        c.args(&spec.args);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = std::process::Command::new(&spec.command);
        c.args(&spec.args);
        c
    }
}

/// Whether a language server command is actually runnable (a rustup proxy
/// without the component installed answers `--version` with an error).
pub fn command_is_runnable(cmd: &str) -> bool {
    let spec = crate::LspSpec {
        language: "any".into(),
        command: cmd.to_string(),
        args: vec!["--version".into()],
        available: true,
    };
    probe_command(&spec)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map(|o| o.status.success() && (!o.stdout.is_empty() || !o.stderr.is_empty()))
        .unwrap_or(false)
}

/// Whether a language server spec is actually runnable. Most servers answer
/// `--version` (checked first). Servers that only start in protocol mode
/// (e.g. `pyright-langserver`, which exits 1 on `--version` and prints
/// "Connection input stream is not set") are probed by spawning them with
/// their args and checking that they stay alive briefly instead of exiting
/// immediately.
pub fn spec_is_runnable(spec: &crate::LspSpec) -> bool {
    if command_is_runnable(&spec.command) {
        return true;
    }
    let mut cmd = probe_command(spec);
    // Keep stdin open (piped, held by the Child): servers that read LSP frames
    // from stdin would exit immediately on EOF if stdin were /dev/null.
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    // Node-based servers (pyright-langserver) need a moment to load modules;
    // a missing module / bad args exits within this window.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    match child.try_wait() {
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            true
        }
        _ => false,
    }
}

/// First detected, available and actually runnable language server for `root`.
///
/// `TESSERA_LSP_CMD` (plus optional `TESSERA_LSP_ARGS`, whitespace separated)
/// overrides the server command — useful for pointing at a language server
/// outside PATH or at a deterministic test double. `TESSERA_LSP_LANG`
/// selects the language ID when no project type was detected.
pub fn find_runnable_spec(root: &Path) -> Option<LspSpec> {
    if let Ok(cmd) = std::env::var("TESSERA_LSP_CMD") {
        let cmd = cmd.trim().to_string();
        if cmd.is_empty() {
            return None;
        }
        let args: Vec<String> = std::env::var("TESSERA_LSP_ARGS")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let detected = detect_lsp_specs(root);
        let language = std::env::var("TESSERA_LSP_LANG")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| detected.first().map(|s| s.language.clone()))
            .unwrap_or_else(|| "rust".to_string());
        let spec = LspSpec { language, command: cmd.clone(), args, available: true };
        if spec_is_runnable(&spec) {
            return Some(spec);
        }
        return None;
    }
    detect_lsp_specs(root)
        .into_iter()
        .find(|s| s.available && spec_is_runnable(s))
}

fn supported_extension(language: &str, file: &str) -> bool {
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let Some((_, ext)) = base.rsplit_once('.') else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    match language {
        "rust" => ext == "rs",
        "python" => matches!(ext.as_str(), "py" | "pyi"),
        "cpp" | "c" => matches!(ext.as_str(), "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx"),
        _ => !ext.is_empty(),
    }
}

fn norm_slashes(s: &str) -> String {
    let replaced = s.replace('\\', "/");
    replaced.strip_prefix("//?/").unwrap_or(&replaced).to_string()
}

/// Workspace-relative label for an absolute path (forward slashes), or the
/// normalized absolute path when it lies outside the workspace.
fn relative_label(root_canon: &Path, path: &Path) -> String {
    let cand = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root_s = norm_slashes(&root_canon.to_string_lossy());
    let cand_s = norm_slashes(&cand.to_string_lossy());
    let (root_cmp, cand_cmp) = if cfg!(windows) {
        (root_s.to_lowercase(), cand_s.to_lowercase())
    } else {
        (root_s.clone(), cand_s.clone())
    };
    if cand_cmp == root_cmp {
        return ".".to_string();
    }
    let prefix = if root_cmp.ends_with('/') { root_cmp } else { format!("{root_cmp}/") };
    if cand_cmp.starts_with(&prefix) {
        if let Some(rel) = cand_s.get(prefix.len()..) {
            return rel.to_string();
        }
    }
    cand_s
}

fn to_file_diagnostic(file: &str, d: &Diagnostic) -> FileDiagnostic {
    FileDiagnostic {
        file: file.to_string(),
        line: d.line + 1, // LSP is 0-based; events/UI use 1-based lines
        character: d.character,
        severity: severity_label(d.severity).to_string(),
        message: d.message.clone(),
        code: d.code.clone(),
        source: d.source.clone(),
    }
}

impl LspDiagnostics {
    pub fn from_spec(root: &Path, spec: LspSpec) -> Self {
        Self {
            root: root.to_path_buf(),
            spec,
            timing: LspTiming::default(),
            state: tokio::sync::Mutex::new(None),
        }
    }

    pub fn with_timing(mut self, timing: LspTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Detect and prepare a provider for `root`; `None` when no language
    /// server is installed and runnable (degrade to build/test verification).
    pub fn detect(root: &Path) -> Option<Arc<Self>> {
        let spec = find_runnable_spec(root)?;
        Some(Arc::new(Self::from_spec(root, spec)))
    }

    pub fn spec(&self) -> &LspSpec {
        &self.spec
    }

    /// Stop the language server if it was started.
    pub async fn shutdown(&self) {
        if let Some(session) = self.state.lock().await.take() {
            session.client.shutdown().await;
        }
    }

    async fn collect(&self, files: &[String]) -> DiagnosticsReport {
        let mut report = DiagnosticsReport::default();
        // Only workspace-relative source files the server understands.
        let mut wanted: Vec<(String, PathBuf)> = Vec::new();
        for f in files {
            let rel = f.replace('\\', "/");
            if rel.is_empty() || rel.starts_with('/') || rel.split('/').any(|s| s == "..") {
                continue;
            }
            if !supported_extension(&self.spec.language, &rel) {
                continue;
            }
            let abs = self.root.join(&rel);
            if !abs.is_file() {
                continue;
            }
            if !wanted.iter().any(|(r, _)| r == &rel) {
                wanted.push((rel, abs));
            }
        }
        if wanted.is_empty() {
            report.available = true;
            report.note = Some(format!(
                "no {} source files among the changed paths",
                self.spec.language
            ));
            return report;
        }

        let mut guard = self.state.lock().await;
        if guard.is_none() {
            let mut client = match LspClient::spawn(&self.spec, &self.root).await {
                Ok(c) => c,
                Err(e) => {
                    report.available = false;
                    report.note = Some(format!("failed to start {}: {e}", self.spec.command));
                    return report;
                }
            };
            if let Err(e) = client.initialize(&self.root).await {
                // Dropping the client kills the child (kill_on_drop).
                report.available = false;
                report.note = Some(format!("{} initialize failed: {e}", self.spec.command));
                return report;
            }
            *guard = Some(Session { client, versions: HashMap::new() });
        }
        let session = guard.as_mut().expect("session just ensured");

        // Open new documents / push changes for already-open ones.
        let mut target_uris: HashSet<String> = HashSet::new();
        let mut sent: Vec<String> = Vec::new();
        for (rel, abs) in &wanted {
            let Ok(text) = std::fs::read_to_string(abs) else {
                continue;
            };
            let uri = path_to_uri(abs);
            let res = match session.versions.get(&uri).copied() {
                Some(prev) => {
                    let next = prev + 1;
                    let r = session.client.did_change(abs, next, text).await;
                    if r.is_ok() {
                        session.versions.insert(uri.clone(), next);
                    }
                    r
                }
                None => {
                    let r = session.client.did_open(abs, &self.spec.language).await;
                    if r.is_ok() {
                        session.versions.insert(uri.clone(), 1);
                    }
                    r
                }
            };
            if let Err(e) = res {
                // Server died or the pipe broke: drop it so the next pass can
                // respawn, and degrade this pass.
                *guard = None;
                report.available = false;
                report.note = Some(format!("language server I/O error: {e}"));
                return report;
            }
            target_uris.insert(uri);
            sent.push(rel.clone());
        }
        // URIs from real servers may differ from ours in drive-letter case or
        // percent-encoding (`file:///c:/...` vs `file:///C:/...`); compare a
        // normalized form (decoded, forward slashes, lowercase on Windows).
        fn norm_uri_key(u: &str) -> String {
            let rest = u.strip_prefix("file://").unwrap_or(u);
            let decoded = super::protocol::percent_decode(rest).replace('\\', "/");
            if cfg!(windows) {
                decoded.to_lowercase()
            } else {
                decoded
            }
        }
        let target_keys: HashSet<String> = target_uris.iter().map(|u| norm_uri_key(u)).collect();
        if target_uris.is_empty() {
            report.available = true;
            report.files = Vec::new();
            report.note = Some("no readable source files to diagnose".into());
            return report;
        }

        // Collect publishDiagnostics with bounded waits. publishDiagnostics
        // replaces the whole diagnostic set for a URI, so keep the latest batch.
        let start = Instant::now();
        let total = Duration::from_millis(self.timing.total_ms);
        let first = Duration::from_millis(self.timing.first_ms);
        let quiet = Duration::from_millis(self.timing.quiet_ms);
        let empty_quiet = Duration::from_millis(self.timing.empty_quiet_ms);
        let mut latest: HashMap<String, (String, Vec<Diagnostic>)> = HashMap::new();
        let mut last_target_at: Option<Instant> = None;
        let mut timed_out_without = false;

        loop {
            let elapsed = start.elapsed();
            if elapsed >= total {
                if last_target_at.is_none() {
                    timed_out_without = true;
                }
                break;
            }
            let total_left = total.saturating_sub(elapsed);
            // Settle fast only when the current latest state holds a non-empty
            // batch for some target. While the latest state is all-empty (cold
            // start, or a server's reload cycle that clears then re-publishes)
            // wait the longer `empty_quiet` window for the follow-up publish.
            let has_nonempty_latest = latest.values().any(|(_, l)| !l.is_empty());
            let settle = if has_nonempty_latest { quiet } else { empty_quiet };
            let wait = match last_target_at {
                None => first.min(total_left).saturating_sub(elapsed),
                Some(t) => settle.saturating_sub(t.elapsed()).min(total_left),
            };
            if wait.is_zero() {
                if last_target_at.is_none() {
                    timed_out_without = true;
                }
                break;
            }
            match session.client.next_diagnostics(wait.as_millis() as u64).await {
                Some((uri, items)) => {
                    let key = norm_uri_key(&uri);
                    if target_keys.contains(&key) {
                        // An empty list clears this document (file became clean),
                        // but on a cold index it may precede the real diagnostics.
                        latest.insert(key, (uri, items));
                        last_target_at = Some(Instant::now());
                    }
                }
                None => {
                    if last_target_at.is_none() {
                        timed_out_without = true;
                    }
                    break;
                }
            }
        }

        let root_canon = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let mut diagnostics: Vec<FileDiagnostic> = Vec::new();
        for (_key, (uri, list)) in &latest {
            let file_label = match uri_to_path(uri) {
                Some(p) => relative_label(&root_canon, &p),
                None => uri.clone(),
            };
            for d in list {
                diagnostics.push(to_file_diagnostic(&file_label, d));
            }
        }
        diagnostics.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then(a.line.cmp(&b.line))
                .then(a.character.cmp(&b.character))
        });

        report.available = true;
        report.files = sent;
        report.diagnostics = diagnostics;
        if timed_out_without {
            report.note = Some(format!(
                "no diagnostics published within {} ms (the server may still be indexing)",
                self.timing.first_ms
            ));
        }
        report
    }
}

#[async_trait::async_trait]
impl DiagnosticsProvider for LspDiagnostics {
    fn handles(&self, file: &str) -> bool {
        supported_extension(&self.spec.language, file)
    }

    async fn diagnose(&self, files: &[String]) -> DiagnosticsReport {
        self.collect(files).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_only_matching_source_extensions() {
        let rust = LspDiagnostics::from_spec(
            Path::new("."),
            LspSpec { language: "rust".into(), command: "rust-analyzer".into(), args: vec![], available: true },
        );
        assert!(rust.handles("src/lib.rs"));
        assert!(rust.handles("src\\main.RS"));
        assert!(!rust.handles("README.md"));
        assert!(!rust.handles("docs/report.docx"));
        let py = LspDiagnostics::from_spec(
            Path::new("."),
            LspSpec { language: "python".into(), command: "pyright-langserver".into(), args: vec![], available: true },
        );
        assert!(py.handles("app/main.py"));
        assert!(py.handles("app/types.pyi"));
        assert!(!py.handles("app/main.rs"));
    }

    #[test]
    fn relative_labels_strip_root_and_keep_outside_paths() {
        let root = std::env::temp_dir().join(format!("tessera_lsp_rel_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        let file = root.join("src").join("lib.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let canon = std::fs::canonicalize(&root).unwrap();
        assert_eq!(relative_label(&canon, &file), "src/lib.rs");
        let outside = std::env::temp_dir().join("elsewhere.rs");
        let label = relative_label(&canon, &outside);
        assert!(label.ends_with("elsewhere.rs"), "{label}");
        assert!(!label.contains("src/lib.rs"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Real-server probe (skips when no runnable language server is installed).
    #[tokio::test]
    async fn real_lsp_detect_when_available() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/rust-app");
        match LspDiagnostics::detect(&root) {
            Some(provider) => {
                let report = provider.diagnose(&["src/lib.rs".to_string()]).await;
                if !report.available {
                    // The detected server failed to start/initialize in this
                    // environment (e.g. a rustup proxy pinned to another
                    // target by rust-toolchain.toml): degrade is acceptable
                    // here; real-server coverage lives in tests/real_servers.rs.
                    eprintln!("real_lsp probe skipped: {:?}", report.note);
                }
                provider.shutdown().await;
            }
            None => {
                // No runnable server on this machine (e.g. rust-analyzer proxy only).
            }
        }
    }
}
