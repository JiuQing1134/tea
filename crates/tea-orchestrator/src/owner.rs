//! Which process works on a task. Every conversation of the desktop and every
//! `te task … --wait` is a process of its own, and they share one task store.
//!
//! A process that runs tasks holds a lock on a file of its own. The operating
//! system lets go of it when the process ends, even after a crash, so a file
//! that can be locked belongs to nobody any more.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) struct Owner {
    id: String,
    locks: PathBuf,
    /// Held from the first task until the end.
    lock: Mutex<Option<File>>,
}

impl Owner {
    pub fn new(workspace: &Path) -> Self {
        Self { id: uuid::Uuid::new_v4().simple().to_string(), locks: workspace.join(".tea").join("locks"), lock: Mutex::new(None) }
    }

    fn lock_file(&self, id: &str) -> PathBuf {
        self.locks.join(format!("tasks-{id}.lock"))
    }

    /// What to write into a task that this process starts.
    pub fn sign(&self) -> Result<String, String> {
        let mut lock = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if lock.is_none() {
            let path = self.lock_file(&self.id);
            let create = || {
                std::fs::create_dir_all(&self.locks)?;
                let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
                fs2::FileExt::try_lock_exclusive(&file)?;
                Ok::<_, std::io::Error>(file)
            };
            *lock = Some(create().map_err(|e| format!("lock {}: {e}", path.display()))?);
        }
        Ok(self.id.clone())
    }

    pub fn is_me(&self, id: &str) -> bool {
        id == self.id
    }

    /// Whether another process signed as `id` and is still running.
    pub fn is_someone_else(&self, id: &str) -> bool {
        // The store may come from a stranger, and this becomes part of a path.
        if self.is_me(id) || uuid::Uuid::try_parse(id).is_err() {
            return false;
        }
        let path = self.lock_file(id);
        let Ok(file) = OpenOptions::new().write(true).open(&path) else {
            // Only a file that is not there says that its owner is gone.
            return path.exists();
        };
        if fs2::FileExt::try_lock_exclusive(&file).is_err() {
            return true;
        }
        let _ = std::fs::remove_file(&path);
        false
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if self.lock.get_mut().unwrap_or_else(|e| e.into_inner()).take().is_some() {
            let _ = std::fs::remove_file(self.lock_file(&self.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_owner_is_known_as_long_as_it_lives() {
        let workspace = std::env::temp_dir().join(format!("tea_owner_{}", uuid::Uuid::new_v4().simple()));
        let (mine, other) = (Owner::new(&workspace), Owner::new(&workspace));
        let id = other.sign().unwrap();
        assert_eq!(id, other.sign().unwrap());
        assert!(mine.is_someone_else(&id) && mine.is_someone_else(&id));
        assert!(!other.is_someone_else(&id));
        drop(other);
        assert!(!mine.is_someone_else(&id));

        // After a crash the file is still there, but nobody holds it.
        std::fs::write(mine.lock_file(&id), "").unwrap();
        assert!(!mine.is_someone_else(&id));
        assert!(!mine.lock_file(&id).exists());

        // A store that came with a repository can say anything.
        let bystander = workspace.join("bystander.lock");
        std::fs::write(&bystander, "").unwrap();
        for id in ["", "../../bystander", "x/../../../bystander"] {
            assert!(!mine.is_someone_else(id));
        }
        assert!(bystander.is_file());
        let _ = std::fs::remove_dir_all(&workspace);
    }
}
