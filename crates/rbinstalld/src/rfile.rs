//! Real files that are handed to dex2oat/profman as file descriptors: `RestorableFile`
//! (`restorable_file.cpp`), `UniqueFile` with its cleanup, the `open_profile` family of
//! `dexopt.cpp`. These always touch the real filesystem (they need descriptors), not the
//! [`crate::fs::Fs`] seam.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

const TMP_SUFFIX: &str = ".tmp";
const BACKUP_SUFFIX: &str = ".backup";

fn cstr(p: &str) -> io::Result<CString> {
    CString::new(p).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

/// `open(path, flags, mode)` returning an owned descriptor (close-on-exec is *not* set when the
/// caller passes no `O_CLOEXEC`; descriptors given to children are made inheritable by the spawner
/// anyway).
pub fn open_raw(path: &str, flags: i32, mode: u32) -> io::Result<OwnedFd> {
    let c = cstr(path)?;
    loop {
        // SAFETY: valid C string.
        let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC, mode as libc::c_uint) };
        if fd >= 0 {
            // SAFETY: just opened.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

pub fn fchmod(fd: RawFd, mode: u32) -> io::Result<()> {
    // SAFETY: fchmod on a caller's descriptor.
    if unsafe { libc::fchmod(fd, mode as libc::mode_t) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

pub fn fchown(fd: RawFd, uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: fchown on a caller's descriptor.
    if unsafe { libc::fchown(fd, uid, gid) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

pub fn flock(fd: RawFd, op: i32) -> io::Result<()> {
    // SAFETY: flock on a caller's descriptor.
    if unsafe { libc::flock(fd, op) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

pub fn file_size(fd: RawFd) -> Option<u64> {
    // SAFETY: fstat into a zeroed struct.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd, &mut st) } == 0).then_some(st.st_size as u64)
}

fn unlink_if_exists(path: &str) {
    let _ = std::fs::remove_file(path); // ENOENT is fine; installd logs other failures
}

/// `clear_profile`: truncate a profile unless its owner holds the lock (then it is running and
/// would write again anyway). `Ok(false)` = could not clear.
pub fn clear_profile(path: &str) -> bool {
    let fd = match open_raw(path, libc::O_WRONLY | libc::O_NOFOLLOW, 0) {
        Ok(fd) => fd,
        Err(e) => return e.raw_os_error() == Some(libc::ENOENT), // nothing to clear is ok
    };
    if flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB).is_err() {
        return false;
    }
    // SAFETY: ftruncate on our descriptor.
    let truncated = unsafe { libc::ftruncate(fd.as_raw_fd(), 0) } == 0;
    let _ = flock(fd.as_raw_fd(), libc::LOCK_UN);
    truncated
}

/// A work file that replaces `path` atomically on commit: written as `path.tmp`, the old file is
/// moved to `path.backup`, then `tmp` is renamed over `path`; a failed commit restores the backup.
/// Dropping an uncommitted file removes the tmp file. (`RestorableFile` of installd.)
pub struct RestorableFile {
    file: Option<File>,
    path: String,
}

impl RestorableFile {
    /// An empty one (`fd() == -1`).
    pub fn none() -> RestorableFile {
        RestorableFile { file: None, path: String::new() }
    }

    /// `CreateWritableFile(path, permissions)`: creates `path.tmp` (an old tmp is deleted first).
    pub fn create_writable(path: &str, permissions: u32) -> RestorableFile {
        let tmp = format!("{path}{TMP_SUFFIX}");
        unlink_if_exists(&tmp);
        let file = if path.is_empty() {
            None
        } else {
            open_raw(&tmp, libc::O_RDWR | libc::O_CREAT, permissions).ok().map(File::from)
        };
        RestorableFile { file, path: path.to_string() }
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_ref().map_or(-1, |f| f.as_raw_fd())
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn is_open(&self) -> bool {
        self.file.is_some()
    }

    /// `reset()`: close and remove the tmp file.
    pub fn reset(&mut self) {
        self.file = None;
        if !self.path.is_empty() {
            unlink_if_exists(&format!("{}{TMP_SUFFIX}", self.path));
        }
    }

    /// `CreateBackupFile`: move the existing file (if any) to `path.backup`.
    pub fn create_backup(&self) -> bool {
        if self.path.is_empty() || std::fs::symlink_metadata(&self.path).is_err() {
            return true;
        }
        let backup = format!("{}{BACKUP_SUFFIX}", self.path);
        unlink_if_exists(&backup);
        std::fs::rename(&self.path, &backup).is_ok()
    }

    /// `CommitWorkFile`: close, then rename tmp over the real path.
    pub fn commit(&mut self) -> bool {
        self.file = None;
        if self.path.is_empty() {
            return true;
        }
        let tmp = format!("{}{TMP_SUFFIX}", self.path);
        if std::fs::rename(&tmp, &self.path).is_err() {
            // Remove both files as renaming can fail due to the original file as well.
            unlink_if_exists(&self.path);
            unlink_if_exists(&tmp);
            return false;
        }
        true
    }

    /// `RestoreBackupFile`.
    pub fn restore_backup(&self) -> bool {
        let backup = format!("{}{BACKUP_SUFFIX}", self.path);
        if self.path.is_empty() || std::fs::symlink_metadata(&backup).is_err() {
            return true;
        }
        unlink_if_exists(&self.path);
        std::fs::rename(&backup, &self.path).is_ok()
    }

    pub fn remove_backup(&self) {
        if !self.path.is_empty() {
            unlink_if_exists(&format!("{}{BACKUP_SUFFIX}", self.path));
        }
    }

    /// `ResetAndRemoveAllFiles`.
    pub fn reset_and_remove_all(&mut self) {
        let p = self.path.clone();
        self.reset();
        Self::remove_all(&p);
    }

    /// `RemoveAllFiles(path)`: tmp, backup and the file itself.
    pub fn remove_all(path: &str) {
        if path.is_empty() {
            return;
        }
        unlink_if_exists(&format!("{path}{TMP_SUFFIX}"));
        unlink_if_exists(&format!("{path}{BACKUP_SUFFIX}"));
        unlink_if_exists(path);
    }
}

impl Drop for RestorableFile {
    fn drop(&mut self) {
        self.reset();
    }
}

/// An input file opened for a child, with an optional cleanup (`UniqueFile`): the reference
/// profile is cleared if dexopt fails.
pub struct OpenFile {
    file: Option<OwnedFd>,
    pub path: String,
    cleanup_profile: bool,
}

impl OpenFile {
    pub fn none() -> OpenFile {
        OpenFile { file: None, path: String::new(), cleanup_profile: false }
    }
    pub fn new(fd: Option<OwnedFd>, path: &str) -> OpenFile {
        OpenFile { file: fd, path: path.to_string(), cleanup_profile: false }
    }
    /// The reference profile: cleared (`clear_profile`) when this is dropped without
    /// [`OpenFile::disable_cleanup`].
    pub fn profile(fd: Option<OwnedFd>, path: &str) -> OpenFile {
        OpenFile { file: fd, path: path.to_string(), cleanup_profile: true }
    }
    pub fn fd(&self) -> RawFd {
        self.file.as_ref().map_or(-1, |f| f.as_raw_fd())
    }
    pub fn disable_cleanup(&mut self) {
        self.cleanup_profile = false;
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        if self.cleanup_profile && !self.path.is_empty() {
            clear_profile(&self.path);
        }
    }
}

/// `open_profile`'s file creation: `open(path, flags|O_NOFOLLOW)`, owned by `uid:uid`, mode set
/// explicitly (the process umask must not matter).
pub fn open_profile(uid: u32, path: &str, flags: i32, mode: u32) -> Option<OwnedFd> {
    let flags = flags | libc::O_NOFOLLOW;
    let fd = if flags & libc::O_CREAT != 0 {
        // create_profile: open, tolerate EEXIST, then give it to the app
        match open_raw(path, flags, mode) {
            Ok(fd) => fd,
            Err(_) => return None,
        }
    } else {
        open_raw(path, flags, 0).ok()?
    };
    if flags & libc::O_CREAT != 0 {
        // Profiles should belong to the app; otherwise dex2oat/profman would be denied.
        if fchown(fd.as_raw_fd(), uid, uid).is_err() {
            return None;
        }
        let _ = fchmod(fd.as_raw_fd(), mode); // not a terminal failure
    }
    Some(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn tmpdir(name: &str) -> String {
        let d = std::env::temp_dir().join(format!("rbinstalld-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.to_str().unwrap().to_string()
    }

    #[test]
    fn restorable_file_commits_over_the_old_file_and_keeps_a_backup_until_removed() {
        let d = tmpdir("restorable");
        let p = format!("{d}/base.odex");
        std::fs::write(&p, b"old").unwrap();
        let mut rf = RestorableFile::create_writable(&p, 0o644);
        assert!(rf.is_open());
        std::fs::File::from(open_raw(&format!("{p}.tmp"), libc::O_WRONLY | libc::O_TRUNC, 0).unwrap())
            .write_all(b"new")
            .unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"old", "the real file is untouched until commit");
        assert!(rf.create_backup());
        assert!(!std::path::Path::new(&p).exists());
        assert_eq!(std::fs::read(format!("{p}.backup")).unwrap(), b"old");
        assert!(rf.commit());
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert!(!std::path::Path::new(&format!("{p}.tmp")).exists());
        rf.remove_backup();
        assert!(!std::path::Path::new(&format!("{p}.backup")).exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn restorable_file_failed_commit_can_be_rolled_back() {
        let d = tmpdir("restore2");
        let p = format!("{d}/a.vdex");
        std::fs::write(&p, b"old").unwrap();
        let rf = RestorableFile::create_writable(&p, 0o644);
        assert!(rf.create_backup());
        assert!(rf.restore_backup());
        assert_eq!(std::fs::read(&p).unwrap(), b"old");
        drop(rf);
        assert!(!std::path::Path::new(&format!("{p}.tmp")).exists(), "drop removes the tmp");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn dropping_an_uncommitted_file_leaves_the_original_alone() {
        let d = tmpdir("restore3");
        let p = format!("{d}/a.odex");
        std::fs::write(&p, b"keep").unwrap();
        {
            let _rf = RestorableFile::create_writable(&p, 0o644);
            assert!(std::path::Path::new(&format!("{p}.tmp")).exists());
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"keep");
        assert!(!std::path::Path::new(&format!("{p}.tmp")).exists());
        RestorableFile::remove_all(&p);
        assert!(!std::path::Path::new(&p).exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn clear_profile_truncates_and_respects_the_lock() {
        let d = tmpdir("clearprof");
        let p = format!("{d}/primary.prof");
        std::fs::write(&p, b"profile data").unwrap();
        assert!(clear_profile(&p));
        assert_eq!(std::fs::read(&p).unwrap().len(), 0);
        // an app that holds the lock keeps its profile
        std::fs::write(&p, b"busy").unwrap();
        let holder = open_raw(&p, libc::O_RDWR, 0).unwrap();
        flock(holder.as_raw_fd(), libc::LOCK_EX).unwrap();
        assert!(!clear_profile(&p));
        assert_eq!(std::fs::read(&p).unwrap(), b"busy");
        drop(holder);
        assert!(clear_profile(&p));
        assert!(clear_profile(&format!("{d}/missing.prof")), "nothing to clear is fine");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn profile_cleanup_on_drop_unless_disabled() {
        let d = tmpdir("profguard");
        let p = format!("{d}/ref.prof");
        std::fs::write(&p, b"data").unwrap();
        {
            let _g = OpenFile::profile(open_raw(&p, libc::O_RDONLY, 0).ok(), &p);
        }
        assert_eq!(std::fs::read(&p).unwrap().len(), 0);
        std::fs::write(&p, b"data").unwrap();
        {
            let mut g = OpenFile::profile(open_raw(&p, libc::O_RDONLY, 0).ok(), &p);
            g.disable_cleanup();
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"data");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn open_profile_creates_with_exact_mode_and_owner() {
        let d = tmpdir("openprof");
        let p = format!("{d}/new.prof");
        let uid = unsafe { libc::geteuid() };
        let fd = open_profile(uid, &p, libc::O_CREAT | libc::O_RDWR, 0o640).unwrap();
        let mut f = File::from(fd);
        f.write_all(b"x").unwrap();
        let md = std::fs::metadata(&p).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!(md.mode() & 0o7777, 0o640);
        assert_eq!(md.uid(), uid);
        // missing without O_CREAT
        assert!(open_profile(uid, &format!("{d}/none.prof"), libc::O_RDONLY, 0).is_none());
        // a symlink is refused (O_NOFOLLOW)
        std::os::unix::fs::symlink(&p, format!("{d}/link.prof")).unwrap();
        assert!(open_profile(uid, &format!("{d}/link.prof"), libc::O_RDONLY, 0).is_none());
        let mut s = String::new();
        File::open(&p).unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "x");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
