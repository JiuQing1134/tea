use crate::types::CapturedExchange;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Callback invoked once per completed exchange.
///
/// The sink is called from the proxy's runtime thread and may be invoked
/// concurrently for different connections, so implementations must be
/// `Send + Sync`. Keep callback work short: a slow callback delays completion
/// of that connection (it does not block other connections while it runs, but
/// it does occupy the runtime worker).
pub type ExchangeSink = Arc<dyn Fn(CapturedExchange) + Send + Sync>;

struct JsonlSinkInner {
    path: PathBuf,
    file: Mutex<File>,
}

/// Appends each captured exchange as one JSON line to a file.
///
/// The directory is created on [`JsonlSink::open`]. Writes are unbounded and
/// flushed line by line, so the file can be tailed while the proxy is running.
/// Clone handles share the same file and mutex.
#[derive(Clone)]
pub struct JsonlSink {
    inner: Arc<JsonlSinkInner>,
}

impl JsonlSink {
    /// Open (or create) the JSONL file and create its parent directories.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|err| format!("create capture dir {}: {err}", parent.display()))?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path).map_err(|err| format!("open capture file {}: {err}", path.display()))?;
        Ok(Self { inner: Arc::new(JsonlSinkInner { path, file: Mutex::new(file) }) })
    }

    /// Path of the JSONL file.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Serialize and append one exchange as a single JSON line.
    pub fn append(&self, exchange: &CapturedExchange) -> Result<(), String> {
        let mut line = serde_json::to_string(exchange).map_err(|err| format!("serialize captured exchange: {err}"))?;
        line.push('\n');
        let mut file = self.inner.file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        file.write_all(line.as_bytes()).map_err(|err| format!("append capture file {}: {err}", self.inner.path.display()))?;
        file.flush().map_err(|err| format!("flush capture file {}: {err}", self.inner.path.display()))
    }

    /// Build an [`ExchangeSink`] that owns this handle. Write failures are
    /// reported to stderr and otherwise dropped so a full disk cannot break the
    /// agent's traffic.
    pub fn into_sink(self) -> ExchangeSink {
        Arc::new(move |exchange| {
            if let Err(err) = self.append(&exchange) {
                eprintln!("tea-capture: jsonl sink write failed: {err}");
            }
        })
    }

    /// Build an [`ExchangeSink`] sharing this handle's file.
    pub fn sink(&self) -> ExchangeSink {
        self.clone().into_sink()
    }
}

/// Convenience constructor: a JSONL file sink ready to pass to [`crate::start`].
pub fn jsonl_sink(path: impl AsRef<Path>) -> Result<ExchangeSink, String> {
    Ok(JsonlSink::open(path)?.into_sink())
}

/// In-memory unbounded channel sink for tests and embedders that consume
/// exchanges asynchronously. Sending never blocks the proxy.
pub fn channel_sink() -> (ExchangeSink, tokio::sync::mpsc::UnboundedReceiver<CapturedExchange>) {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let sink: ExchangeSink = Arc::new(move |exchange| {
        // Sending fails only after the receiver is dropped; at that point the
        // caller no longer wants exchanges.
        let _ = sender.send(exchange);
    });
    (sink, receiver)
}
