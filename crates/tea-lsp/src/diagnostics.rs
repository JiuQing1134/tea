//! Language-server diagnostics provider for the kernel (Phase 2).
//!
//! `LspDiagnostics` owns a lazily spawned diagnostics-only language server
//! (`rust-analyzer` / `pyright` / `clangd`), keeps opened documents updated via
//! `didOpen`/`didChange`, and collects `publishDiagnostics` notifications with
//! bounded waits. Every failure mode (missing binary, crash, timeout) degrades
//! to `available: false` with a human-readable note — it never blocks a turn.

use crate::client::{detect_lsp_specs, is_about_options, needs_trust, server_command, LspSpec};
use crate::protocol::{uri_to_path, Diagnostic};
use crate::session::Session;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tea_protocol::{severity_label, DiagnosticsProvider, DiagnosticsReport, FileDiagnostic};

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

/// Diagnostics provider backed by an external language server.
pub struct LspDiagnostics {
    root: PathBuf,
    spec: LspSpec,
    timing: LspTiming,
    /// The server needs a trusted workspace and this one is not: never start it,
    /// only say why there are no diagnostics.
    withheld: bool,
    state: tokio::sync::Mutex<Option<Session>>,
}

const DETECT_CACHE_TTL: Duration = Duration::from_secs(60);
static DETECT_CACHE: LazyLock<Mutex<HashMap<String, (Instant, Option<LspSpec>)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn detect_cache_key(root: &Path) -> String {
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let env_part = |name: &str| std::env::var(name).unwrap_or_default();
    format!("{}|{}|{}|{}", canonical.to_string_lossy(), env_part("TEA_LSP_CMD"), env_part("TEA_LSP_ARGS"), env_part("TEA_LSP_LANG"))
}

/// Whether a language server command is actually runnable (a rustup proxy
/// without the component installed answers `--version` with an error).
pub fn command_is_runnable(cmd: &str) -> bool {
    let spec = crate::LspSpec { language: "any".into(), command: cmd.to_string(), args: vec!["--version".into()], available: true };
    server_command(&spec)
        .into_std()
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
    let mut cmd = server_command(spec).into_std();
    // Keep stdin open (piped, held by the Child): servers that read LSP frames
    // from stdin would exit immediately on EOF if stdin were /dev/null.
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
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

/// Installed language servers for `root`, best first. Starts none of them.
///
/// `TEA_LSP_CMD` (plus optional `TEA_LSP_ARGS`, whitespace separated)
/// overrides the server command — useful for pointing at a language server
/// outside PATH or at a deterministic test double. `TEA_LSP_LANG`
/// selects the language ID when no project type was detected.
pub fn candidate_specs(root: &Path) -> Vec<LspSpec> {
    let detected = detect_lsp_specs(root);
    let Ok(cmd) = std::env::var("TEA_LSP_CMD") else {
        return detected.into_iter().filter(|s| s.available).collect();
    };
    let command = cmd.trim().to_string();
    if command.is_empty() {
        return Vec::new();
    }
    let args: Vec<String> = std::env::var("TEA_LSP_ARGS").unwrap_or_default().split_whitespace().map(str::to_string).collect();
    let language = std::env::var("TEA_LSP_LANG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| detected.first().map(|s| s.language.clone()))
        .unwrap_or_else(|| "rust".to_string());
    vec![LspSpec { language, command, args, available: true }]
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
    let (root_cmp, cand_cmp) = if cfg!(windows) { (root_s.to_lowercase(), cand_s.to_lowercase()) } else { (root_s.clone(), cand_s.clone()) };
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
        Self { root: root.to_path_buf(), spec, timing: LspTiming::default(), withheld: false, state: tokio::sync::Mutex::new(None) }
    }

    pub fn with_timing(mut self, timing: LspTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Detect and prepare a provider for `root`; `None` when no language
    /// server is installed and runnable (degrade to build/test verification).
    /// In an untrusted workspace, a server that [`needs_trust`] is not started,
    /// not even to see whether it runs.
    pub fn detect(root: &Path, trusted: bool) -> Option<Arc<Self>> {
        if !trusted {
            if let Some(spec) = candidate_specs(root).into_iter().find(needs_trust) {
                return Some(Arc::new(Self { withheld: true, ..Self::from_spec(root, spec) }));
            }
        }
        let key = detect_cache_key(root);
        let cached = {
            let cache = DETECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.get(&key).and_then(|(at, spec)| (at.elapsed() < DETECT_CACHE_TTL).then(|| spec.clone()))
        };
        let spec = match cached {
            Some(spec) => spec,
            None => {
                let found = candidate_specs(root).into_iter().find(spec_is_runnable);
                let mut cache = DETECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                cache.retain(|_, (at, _)| at.elapsed() < DETECT_CACHE_TTL);
                if cache.len() > 128 {
                    cache.clear();
                }
                cache.insert(key, (Instant::now(), found.clone()));
                found
            }
        }?;
        // Each caller gets its own server session/lifecycle; only the expensive
        // process/PATH probe result is cached.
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
        let unavailable = |note: String| DiagnosticsReport { note: Some(note), ..Default::default() };
        if self.withheld {
            return unavailable(format!(
                "{} runs programs that the project chooses, so it starts only in a trusted workspace (`te trust allow`)",
                self.spec.command
            ));
        }
        let mut report = DiagnosticsReport { available: true, ..Default::default() };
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
            report.note = Some(format!("no {} source files among the changed paths", self.spec.language));
            return report;
        }

        let mut guard = self.state.lock().await;
        let session = match guard.as_mut() {
            Some(session) => session,
            None => match Session::start(&self.spec, &self.root).await {
                Ok(session) => guard.insert(session),
                Err(note) => return unavailable(note),
            },
        };
        let docs = session.open(&wanted).await;
        let result = match docs {
            Ok(docs) => session.diagnose(&docs, self.timing).await.map(|answers| (docs, answers)),
            Err(e) => Err(e),
        };
        let why_missing = if !session.client.is_running() {
            "the language server exited".to_string()
        } else if !session.client.is_ready() {
            format!("{} is still loading the project", self.spec.command)
        } else {
            "no diagnostics in time (the server may still be indexing)".to_string()
        };
        // A dead server is dropped here and started again by the next pass.
        if result.is_err() || !session.client.is_running() {
            *guard = None;
        }
        let (docs, answers) = match result {
            Ok(done) => done,
            Err(e) => return unavailable(format!("language server I/O error: {e}")),
        };
        if docs.is_empty() {
            report.note = Some("no readable source files to diagnose".into());
            return report;
        }

        let root_canon = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let mut missing: Vec<String> = Vec::new();
        for (doc, answer) in docs.into_iter().zip(answers) {
            let Some(items) = answer else {
                missing.push(doc.file);
                continue;
            };
            let label = uri_to_path(&doc.uri).map_or_else(|| doc.uri.clone(), |p| relative_label(&root_canon, &p));
            report.diagnostics.extend(items.iter().filter(|d| !is_about_options(d)).map(|d| to_file_diagnostic(&label, d)));
            report.files.push(doc.file);
        }
        report.diagnostics.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)).then(a.character.cmp(&b.character)));
        if !missing.is_empty() {
            report.available = !report.files.is_empty();
            report.note = Some(format!("{why_missing}; not checked: {}", missing.join(", ")));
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
        let rust =
            LspDiagnostics::from_spec(Path::new("."), LspSpec { language: "rust".into(), command: "rust-analyzer".into(), args: vec![], available: true });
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
        let root = std::env::temp_dir().join(format!("tea_lsp_rel_{}", std::process::id()));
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
        match LspDiagnostics::detect(&root, true) {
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
