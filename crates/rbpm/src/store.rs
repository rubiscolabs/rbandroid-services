//! Persistence behind a trait: named text blobs (`packages.json`, `packages.list`, `package_cache.json`).
//! The core never touches the file system itself.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub trait Store {
    fn read(&self, name: &str) -> Option<String>;
    /// Atomically replace the blob.
    fn write(&mut self, name: &str, data: &str) -> Result<(), String>;
    fn remove(&mut self, name: &str);
}

/// In-memory store. Cloning shares the contents (so a test can keep a handle and "reboot" a new
/// `PackageManager` on the same data).
#[derive(Clone, Default)]
pub struct MemStore {
    inner: Arc<Mutex<BTreeMap<String, String>>>,
    /// Fail every write (to test error handling).
    pub fail_writes: Arc<Mutex<bool>>,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }
    pub fn get(&self, name: &str) -> Option<String> {
        self.inner.lock().unwrap().get(name).cloned()
    }
    pub fn names(&self) -> Vec<String> {
        self.inner.lock().unwrap().keys().cloned().collect()
    }
}

impl Store for MemStore {
    fn read(&self, name: &str) -> Option<String> {
        self.get(name)
    }
    fn write(&mut self, name: &str, data: &str) -> Result<(), String> {
        if *self.fail_writes.lock().unwrap() {
            return Err("injected write failure".into());
        }
        self.inner.lock().unwrap().insert(name.to_string(), data.to_string());
        Ok(())
    }
    fn remove(&mut self, name: &str) {
        self.inner.lock().unwrap().remove(name);
    }
}

/// Directory-backed store (`/data/system/rbpm/`): write to `name.tmp`, then rename over `name`; a
/// leftover `.tmp` next to a missing file is used on read (the `packages-backup.xml` role).
pub struct FileStore {
    dir: std::path::PathBuf,
}

impl FileStore {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> FileStore {
        FileStore { dir: dir.into() }
    }
}

impl Store for FileStore {
    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(name)).ok().or_else(|| std::fs::read_to_string(self.dir.join(format!("{name}.tmp"))).ok())
    }
    fn write(&mut self, name: &str, data: &str) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let tmp = self.dir.join(format!("{name}.tmp"));
        let dst = self.dir.join(name);
        std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &dst).map_err(|e| e.to_string())
    }
    fn remove(&mut self, name: &str) {
        let _ = std::fs::remove_file(self.dir.join(name));
        let _ = std::fs::remove_file(self.dir.join(format!("{name}.tmp")));
    }
}
