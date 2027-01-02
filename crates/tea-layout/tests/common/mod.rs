//! Small projects on the disk for the tests in this folder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tea_layout::{check_new_path, LayoutRules, Violation};

pub struct Project {
    pub root: PathBuf,
}

impl Project {
    pub fn new(files: &[&str]) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("tea_layout_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        // Below a plain name, because a project may have a file with its own name at the root.
        let base = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        let project = Self { root: base.join("shop") };
        std::fs::create_dir_all(&project.root).unwrap();
        files.iter().for_each(|file| project.add(file));
        project
    }

    pub fn add(&self, file: &str) {
        let path = self.root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    pub fn rules(&self) -> LayoutRules {
        LayoutRules::resolve_for_in(&self.root, &self.root.join("no-user-config"))
    }

    pub fn check(&self, path: &str) -> Option<Violation> {
        check_new_path(&self.rules(), &self.root, path)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.root.parent().unwrap());
    }
}
