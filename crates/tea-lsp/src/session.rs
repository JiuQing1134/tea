//! One running language server and the documents it has open.

use crate::client::{exited, LspClient, LspSpec, ServerEvent};
use crate::diagnostics::LspTiming;
use crate::protocol::{diagnostic_from_raw, path_to_uri, percent_decode, Diagnostic};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tea_workspace::text_file::TextFile;

/// A document whose current text was sent to the server.
pub(crate) struct Document {
    /// Workspace-relative path.
    pub file: String,
    pub uri: String,
    version: i64,
}

/// The diagnostics per document; `None` when the server gave none in time.
pub(crate) type Answers = Vec<Option<Vec<Diagnostic>>>;

pub(crate) struct Session {
    pub client: LspClient,
    language: String,
    /// uri -> last document version sent to the server.
    versions: HashMap<String, i64>,
}

/// URIs from real servers may differ from ours in drive-letter case or
/// percent-encoding (`file:///c:/...` vs `file:///C:/...`); compare a
/// normalized form (decoded, forward slashes, lowercase on Windows).
fn uri_key(uri: &str) -> String {
    let decoded = percent_decode(uri.strip_prefix("file://").unwrap_or(uri)).replace('\\', "/");
    if cfg!(windows) {
        decoded.to_lowercase()
    } else {
        decoded
    }
}

/// `ServerCancelled` and `ContentModified`: the server was busy with a change.
fn may_ask_again(reply: &Value) -> bool {
    matches!(reply.pointer("/error/code").and_then(Value::as_i64), Some(-32802 | -32801))
}

impl Session {
    pub async fn start(spec: &LspSpec, root: &Path) -> Result<Self, String> {
        let mut client = LspClient::spawn(spec, root).await.map_err(|e| format!("failed to start {}: {e}", spec.command))?;
        // Dropping the client kills the child (kill_on_drop).
        client.initialize(root).await.map_err(|e| format!("{} initialize failed: {e}", spec.command))?;
        Ok(Self { client, language: spec.language.clone(), versions: HashMap::new() })
    }

    /// Send the current text of `files`, as `(workspace-relative, absolute)`
    /// paths. Files that cannot be read as text are left out.
    pub async fn open(&mut self, files: &[(String, PathBuf)]) -> io::Result<Vec<Document>> {
        // Whatever still waits here after an earlier pass belongs to an older text.
        while !self.versions.is_empty() && self.client.next_event(Duration::ZERO).await.is_some() {}
        let mut docs = Vec::new();
        for (file, path) in files {
            let Ok(TextFile { text, .. }) = TextFile::read(path, None) else {
                continue;
            };
            let uri = path_to_uri(path);
            // Counted before sending: when this pass is cancelled, the client
            // still finishes the message at the next one.
            let count = self.versions.entry(uri.clone()).or_insert(0);
            *count += 1;
            let version = *count;
            if version == 1 {
                self.client.did_open(path, &self.language).await?;
            } else {
                self.client.did_change(path, version, text).await?;
            }
            docs.push(Document { file: file.clone(), uri, version });
        }
        Ok(docs)
    }

    /// The diagnostics for the text that [`Self::open`] has sent.
    pub async fn diagnose(&mut self, docs: &[Document], timing: LspTiming) -> io::Result<Answers> {
        if !self.client.answers_pulls() {
            return Ok(self.wait_for_published(docs, timing).await);
        }
        let deadline = Instant::now() + Duration::from_millis(timing.total_ms);
        let mut answers = Answers::new();
        for doc in docs {
            answers.push(self.pull(doc, deadline).await?);
        }
        Ok(answers)
    }

    /// Ask for the diagnostics of one document. Published ones can belong to an
    /// older text: rust-analyzer puts the new version on earlier results, and
    /// publishes nothing when an edit leaves the results as they are.
    async fn pull(&mut self, doc: &Document, deadline: Instant) -> io::Result<Option<Vec<Diagnostic>>> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            if !self.client.is_ready() {
                if self.client.next_event(left).await.is_none() && !self.client.is_running() {
                    return Err(exited());
                }
                continue;
            }
            let reply = match self.client.request_within("textDocument/diagnostic", json!({"textDocument": {"uri": doc.uri}}), left).await {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(None),
                reply => reply?,
            };
            while self.client.next_event(Duration::ZERO).await.is_some() {}
            if !self.client.is_ready() {
                // The project is being loaded again, so the answer may be incomplete.
                continue;
            }
            if let Some(items) = reply.pointer("/result/items").and_then(Value::as_array) {
                return Ok(Some(items.iter().filter_map(|raw| diagnostic_from_raw(&doc.uri, raw)).collect()));
            }
            if !may_ask_again(&reply) {
                let reason = reply.pointer("/error/message").and_then(Value::as_str).unwrap_or("unexpected answer");
                return Err(io::Error::other(format!("textDocument/diagnostic: {reason}")));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait for the server to publish diagnostics, with the limits of `timing`.
    /// A publish replaces the whole set of a document, so the latest one counts.
    async fn wait_for_published(&mut self, docs: &[Document], timing: LspTiming) -> Answers {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(timing.total_ms);
        let keys: Vec<String> = docs.iter().map(|doc| uri_key(&doc.uri)).collect();
        let mut latest: Vec<Option<(Option<i64>, Vec<Diagnostic>)>> = docs.iter().map(|_| None).collect();
        // `first_ms` starts when the project is loaded.
        let mut loaded = self.client.is_ready().then_some(start);
        let mut last: Option<Instant> = None;
        loop {
            // A batch whose LSP `version` equals the exact document version we
            // just sent is authoritative (even when empty/clean): do not make
            // clean versioned results wait the cold-index `empty_quiet` window.
            // Servers omitting `version` keep the conservative BUG-122 policy,
            // and so does rust-analyzer (see `pull`).
            let final_version = !self.client.reports_status() && docs.iter().zip(&latest).all(|(doc, l)| matches!(l, Some((Some(v), _)) if *v == doc.version));
            let found = latest.iter().flatten().any(|(_, items)| !items.is_empty());
            let settle = if final_version {
                timing.quiet_ms.min(200)
            } else if found {
                timing.quiet_ms
            } else {
                timing.empty_quiet_ms
            };
            let until = match (last, loaded) {
                (Some(at), _) => at + Duration::from_millis(settle),
                (None, Some(at)) => at + Duration::from_millis(timing.first_ms),
                (None, None) => deadline,
            };
            let left = until.min(deadline).saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.client.next_event(left).await {
                Some(ServerEvent::Ready(true)) => {
                    loaded = Some(Instant::now());
                    last = None;
                }
                Some(ServerEvent::Ready(false)) => {}
                Some(ServerEvent::Published { uri, version, items }) => {
                    let Some(at) = keys.iter().position(|key| *key == uri_key(&uri)) else {
                        continue;
                    };
                    if version.is_some_and(|v| v < docs[at].version) {
                        continue;
                    }
                    latest[at] = Some((version, items));
                    if self.client.is_ready() {
                        last = Some(Instant::now());
                    }
                }
                None => break,
            }
        }
        if !self.client.is_ready() {
            return docs.iter().map(|_| None).collect();
        }
        latest.into_iter().map(|l| l.map(|(_, items)| items)).collect()
    }
}
