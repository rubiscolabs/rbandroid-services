//! `FileStore`: the `rbperm::Store` of a real server: one file per key in a directory (`/data/system/` on the phone),
//! replaced atomically (`write` to `<key>.tmp`, `fsync`, `rename`) so a crash leaves the old or the new state, never half.

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use rbperm::Store;

pub struct FileStore {
    dir: PathBuf,
}

impl FileStore {
    /// The directory is created on the first write.
    pub fn new(dir: impl Into<PathBuf>) -> FileStore {
        FileStore { dir: dir.into() }
    }

    fn path(&self, key: &str) -> Option<PathBuf> {
        // keys are fixed names; refuse anything that could leave the directory
        if key.is_empty() || key.contains('/') || key.contains("..") {
            return None;
        }
        Some(self.dir.join(key))
    }
}

impl Store for FileStore {
    fn read(&self, key: &str) -> Option<String> {
        fs::read_to_string(self.path(key)?).ok()
    }

    fn write(&mut self, key: &str, data: &str) {
        let Some(path) = self.path(key) else { return };
        let _ = fs::create_dir_all(&self.dir);
        let tmp = path.with_extension("tmp");
        let res = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(data.as_bytes())?;
            f.sync_all()?;
            fs::rename(&tmp, &path)
        })();
        if let Err(e) = res {
            eprintln!("rbsvc-perm: cannot save {}: {e}", path.display());
            let _ = fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbsvc-perm-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn write_read_replace_and_no_leftovers() {
        let dir = tmp("rw");
        let mut s = FileStore::new(&dir);
        assert_eq!(s.read("permissions.rbstate"), None);
        s.write("permissions.rbstate", "one");
        assert_eq!(s.read("permissions.rbstate").as_deref(), Some("one"));
        s.write("permissions.rbstate", "two\nlines\n%00");
        assert_eq!(s.read("permissions.rbstate").as_deref(), Some("two\nlines\n%00"));
        let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names, vec!["permissions.rbstate".to_string()], "no temp file is left behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_cannot_escape_the_directory() {
        let dir = tmp("esc");
        let mut s = FileStore::new(&dir);
        s.write("../evil", "x");
        s.write("a/b", "x");
        s.write("", "x");
        assert!(!dir.exists() || fs::read_dir(&dir).unwrap().count() == 0);
        assert_eq!(s.read("../evil"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unwritable_directory_does_not_panic() {
        let mut s = FileStore::new("/proc/rbsvc-perm-cannot-exist/x");
        s.write("k", "v");
        assert_eq!(s.read("k"), None);
    }
}
