//! Thin, checked wrappers over the syscalls an init needs (mount, mknod-ish, chown, namespaces).
//!
//! Everything returns `io::Result` with the path/arguments in the error, because the first thing you
//! need when an Android userland does not come up is to know *which* mount or node was missing.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn cstr(p: impl AsRef<Path>) -> io::Result<CString> {
    CString::new(p.as_ref().as_os_str().as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))
}

fn last(what: String) -> io::Error {
    let e = io::Error::last_os_error();
    io::Error::new(e.kind(), format!("{what}: {e}")).into_with_raw(e.raw_os_error())
}

trait WithRaw {
    fn into_with_raw(self, raw: Option<i32>) -> io::Error;
}
impl WithRaw for io::Error {
    fn into_with_raw(self, raw: Option<i32>) -> io::Error {
        match raw {
            // Keep the errno so callers can still match on it, but keep our message.
            Some(r) => {
                let msg = self.to_string();
                io::Error::other(Errno(r, msg))
            }
            None => self,
        }
    }
}

/// An error that remembers its errno.
#[derive(Debug)]
pub struct Errno(pub i32, pub String);
impl std::fmt::Display for Errno {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Errno {}

/// errno of an error produced by this module (or any `io::Error`).
pub fn errno_of(e: &io::Error) -> Option<i32> {
    e.raw_os_error().or_else(|| e.get_ref().and_then(|i| i.downcast_ref::<Errno>()).map(|x| x.0))
}

pub fn mount(src: &str, target: impl AsRef<Path>, fstype: Option<&str>, flags: u64, data: Option<&str>) -> io::Result<()> {
    let t = target.as_ref();
    let (s, t_c) = (CString::new(src).unwrap(), cstr(t)?);
    let f = fstype.map(|x| CString::new(x).unwrap());
    let d = data.map(|x| CString::new(x).unwrap());
    // SAFETY: all pointers are NUL-terminated CStrings that outlive the call; null is allowed for fstype/data.
    let r = unsafe {
        libc::mount(
            s.as_ptr(),
            t_c.as_ptr(),
            f.as_ref().map_or(std::ptr::null(), |x| x.as_ptr()),
            flags,
            d.as_ref().map_or(std::ptr::null(), |x| x.as_ptr().cast()),
        )
    };
    if r != 0 {
        return Err(last(format!(
            "mount {} {} on {} (flags {:#x}{})",
            fstype.unwrap_or("-"),
            src,
            t.display(),
            flags,
            data.map(|d| format!(", {d}")).unwrap_or_default()
        )));
    }
    Ok(())
}

/// `mount -t FSTYPE SRC TARGET`, creating TARGET.
pub fn mount_fs(src: &str, target: impl AsRef<Path>, fstype: &str, flags: u64, data: Option<&str>) -> io::Result<()> {
    mkdir_p(target.as_ref(), 0o755)?;
    mount(src, target, Some(fstype), flags, data)
}

/// `mount --bind SRC TARGET` (recursive if `rec`), creating TARGET (a dir, or an empty file if SRC is a file).
pub fn bind(src: impl AsRef<Path>, target: impl AsRef<Path>, rec: bool) -> io::Result<()> {
    let (src, target) = (src.as_ref(), target.as_ref());
    if src.is_dir() {
        mkdir_p(target, 0o755)?;
    } else {
        if let Some(p) = target.parent() {
            mkdir_p(p, 0o755)?;
        }
        if !target.exists() {
            std::fs::File::create(target)?;
        }
    }
    let flags = libc::MS_BIND | if rec { libc::MS_REC } else { 0 };
    mount(&src.to_string_lossy(), target, None, flags, None)
}

/// Make an existing mount point read-only (bind remount).
///
/// A bind mount of a file on a tmpfs/other mount that has `nosuid,nodev,...` (the phone's `/run/user/UID`) inherits those flags as LOCKED ones in a
/// user namespace: a remount that does not repeat them fails with EPERM. So the target's own flags (statvfs) are carried over.
pub fn remount_ro(target: impl AsRef<Path>) -> io::Result<()> {
    remount_bind_with(target, libc::MS_RDONLY)
}

/// Remount an existing bind mount point adding `extra` flags (`MS_RDONLY`, `MS_NOSUID | MS_NODEV`, ...), keeping the flags it has.
pub fn remount_bind_with(target: impl AsRef<Path>, extra: libc::c_ulong) -> io::Result<()> {
    let target = target.as_ref();
    let mut keep: libc::c_ulong = 0;
    if let Ok(c) = cstr(target) {
        // SAFETY: statvfs on a valid NUL-terminated path with a zeroed out-struct.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 {
            for (st_flag, ms_flag) in [
                (libc::ST_NOSUID, libc::MS_NOSUID),
                (libc::ST_NODEV, libc::MS_NODEV),
                (libc::ST_NOEXEC, libc::MS_NOEXEC),
                (libc::ST_NOATIME, libc::MS_NOATIME),
                (libc::ST_NODIRATIME, libc::MS_NODIRATIME),
            ] {
                if st.f_flag & st_flag != 0 {
                    keep |= ms_flag;
                }
            }
        }
    }
    mount("none", target, None, libc::MS_REMOUNT | libc::MS_BIND | extra | keep, None)
}

pub fn set_propagation(target: impl AsRef<Path>, flag: u64) -> io::Result<()> {
    mount("none", target, None, flag, None)
}

pub fn mkdir_p(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(mode).create(p)
}

/// `mkdir -p` + `chmod` + `chown` (init's `mkdir PATH MODE USER GROUP`: applies mode and owner even when it exists).
pub fn mkdir_own(p: &Path, mode: u32, uid: u32, gid: u32) -> io::Result<()> {
    mkdir_p(p, mode)?;
    chmod(p, mode)?;
    chown(p, uid, gid)
}

pub fn chmod(p: &Path, mode: u32) -> io::Result<()> {
    let c = cstr(p)?;
    // SAFETY: c is a valid NUL-terminated path.
    if unsafe { libc::chmod(c.as_ptr(), mode) } != 0 {
        return Err(last(format!("chmod {:o} {}", mode, p.display())));
    }
    Ok(())
}

pub fn chown(p: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let c = cstr(p)?;
    // SAFETY: c is a valid NUL-terminated path; lchown does not follow symlinks.
    if unsafe { libc::lchown(c.as_ptr(), uid, gid) } != 0 {
        return Err(last(format!("chown {uid}:{gid} {}", p.display())));
    }
    Ok(())
}

pub fn symlink(target: &str, link: &Path) -> io::Result<()> {
    if let Some(p) = link.parent() {
        mkdir_p(p, 0o755)?;
    }
    match std::os::unix::fs::symlink(target, link) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        r => r,
    }
}

pub fn unshare(flags: i32) -> io::Result<()> {
    // SAFETY: plain syscall.
    if unsafe { libc::unshare(flags) } != 0 {
        return Err(last(format!("unshare({flags:#x})")));
    }
    Ok(())
}

pub fn sethostname(name: &str) -> io::Result<()> {
    // SAFETY: pointer/len of a live str.
    if unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) } != 0 {
        return Err(last("sethostname".into()));
    }
    Ok(())
}

/// Write a file, ignoring nothing: init's `write PATH VALUE`.
pub fn write_file(p: impl AsRef<Path>, v: &str) -> io::Result<()> {
    std::fs::write(p.as_ref(), v).map_err(|e| io::Error::new(e.kind(), format!("write {}: {e}", p.as_ref().display())))
}

/// Is `p` a mount point (device differs from its parent's)?
pub fn is_mountpoint(p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(a), Some(par)) = (std::fs::metadata(p), p.parent()) else { return false };
    std::fs::metadata(par).map(|b| b.dev() != a.dev()).unwrap_or(false)
}
