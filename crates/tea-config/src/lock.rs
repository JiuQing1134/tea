//! One writer at a time for the files below the config directory.
//!
//! Every conversation in the desktop is its own `te rpc` process. Changing a
//! shared file means reading it, editing it and writing it back; without a
//! lock two processes undo each other's changes, and a revoked grant returns.

use std::fs::{File, OpenOptions};
use std::io::{Error, Result};
use std::path::Path;

/// Held while a shared config file is read, changed and written back. Taking
/// it twice in one thread deadlocks.
pub struct ConfigLock {
    _file: File,
}

impl ConfigLock {
    /// Waits for the other writer; the system releases the lock on exit.
    pub fn acquire(config_dir: &Path) -> Result<Self> {
        let path = config_dir.join(".config.lock");
        let lock = || {
            std::fs::create_dir_all(config_dir)?;
            let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path)?;
            fs2::FileExt::lock_exclusive(&file)?;
            Ok(Self { _file: file })
        };
        lock().map_err(|e: Error| Error::new(e.kind(), format!("cannot lock {}: {e}", path.display())))
    }
}
