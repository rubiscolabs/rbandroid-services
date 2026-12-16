//! `bindApplication` inputs: the shared-memory region and a ready-made [`BootInfo`] for a device.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

use rbabi_app::{application_shared_memory_image, Configuration, FdHandle};
use rbbinder::SpIBinder;

use crate::traits::*;

/// Creates the `applicationSharedMemoryFd` memfd (`APPLICATION_SHARED_MEMORY_SIZE` bytes, filled with
/// `application_shared_memory_image(feature_versions)`), sealed against writes so that apps can only map it read-only.
pub fn shared_memory_fd(feature_versions: &[i32]) -> Result<FdHandle, String> {
    let image = application_shared_memory_image(feature_versions).map_err(|e| format!("image: {e}"))?;
    let name = std::ffi::CString::new("rbam-application-shared-memory").unwrap();
    // SAFETY: memfd_create with a valid NUL-terminated name; the returned fd is owned by us.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(format!("memfd_create: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: `fd` is a fresh descriptor we own.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut off = 0;
    while off < image.len() {
        // SAFETY: writing from a valid buffer slice to our fd.
        let n = unsafe { libc::write(fd, image[off..].as_ptr().cast(), image.len() - off) };
        if n <= 0 {
            return Err(format!("write: {}", std::io::Error::last_os_error()));
        }
        off += n as usize;
    }
    // F_ADD_SEALS: F_SEAL_SEAL(1) | F_SEAL_SHRINK(2) | F_SEAL_GROW(4) | F_SEAL_WRITE(8)
    // SAFETY: fcntl on our fd.
    unsafe { libc::fcntl(fd, 1033, 1 | 2 | 4 | 8) };
    Ok(FdHandle::new(owned))
}

/// A [`BootInfo`] over a configuration, the shared-memory region and a service lookup function
/// (`ServiceManager.getService`).
pub struct DefaultBootInfo {
    pub config: std::sync::Mutex<Configuration>,
    pub fd: FdHandle,
    pub lookup: Arc<dyn Fn(&str) -> Option<SpIBinder> + Send + Sync>,
}

impl DefaultBootInfo {
    pub fn new(config: Configuration, feature_versions: &[i32], lookup: Arc<dyn Fn(&str) -> Option<SpIBinder> + Send + Sync>) -> Result<Self, String> {
        Ok(DefaultBootInfo { config: std::sync::Mutex::new(config), fd: shared_memory_fd(feature_versions)?, lookup })
    }
}

impl BootInfo for DefaultBootInfo {
    fn configuration(&self) -> Configuration {
        self.config.lock().unwrap().clone()
    }
    fn application_shared_memory_fd(&self) -> FdHandle {
        self.fd.clone()
    }
    fn common_services(&self, isolated: bool) -> Vec<(String, Option<SpIBinder>)> {
        let names = if isolated { ISOLATED_SERVICE_NAMES } else { COMMON_SERVICE_NAMES };
        // addServiceToMap: only services that are registered
        names.iter().filter_map(|n| (self.lookup)(n).map(|b| (n.to_string(), Some(b)))).collect()
    }
}
