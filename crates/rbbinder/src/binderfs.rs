//! binderfs: making binder devices inside a binderfs mount.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::sys::*;

/// Adds a binder device named `name` to the binderfs mounted at `mount`
/// (through its `binder-control`) and returns its path. Each device is a
/// separate binder "context": its own context manager, its own handles.
pub fn create_device(mount: impl AsRef<Path>, name: &str) -> io::Result<PathBuf> {
    let ctl = mount.as_ref().join("binder-control");
    let c = CString::new(ctl.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: plain open/ioctl/close.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut req = BinderfsDeviceRequest::new(name);
    let r = unsafe { libc::ioctl(fd, BINDER_CTL_ADD as _, &mut req) };
    let err = io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if r < 0 {
        return Err(err);
    }
    Ok(mount.as_ref().join(name))
}

/// The binderfs mount the test sandbox (tools/binderfs-run.sh) provides.
pub fn sandbox_mount() -> Option<PathBuf> {
    std::env::var_os("RB_BINDERFS").map(PathBuf::from)
}
