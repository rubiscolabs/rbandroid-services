//! A `__system_property_set` for Rust programs (and tests): talks to the property service
//! socket exactly like bionic's `system_property_set.cpp` does.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::code::*;

/// Default socket path.
pub const PROPERTY_SERVICE_SOCKET: &str = "/dev/socket/property_service";

/// Set a property through the `PROP_MSG_SETPROP2` protocol. Returns the service's reply code
/// (`PROP_SUCCESS` = 0 or a `PROP_ERROR_*`), or an I/O error.
pub fn set_property(socket: &Path, name: &str, value: &str) -> io::Result<u32> {
    let mut s = UnixStream::connect(socket)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut msg = Vec::with_capacity(12 + name.len() + value.len());
    msg.extend_from_slice(&PROP_MSG_SETPROP2.to_le_bytes());
    msg.extend_from_slice(&(name.len() as u32).to_le_bytes());
    msg.extend_from_slice(name.as_bytes());
    msg.extend_from_slice(&(value.len() as u32).to_le_bytes());
    msg.extend_from_slice(value.as_bytes());
    // bionic sends this with one writev
    s.write_all(&msg)?;
    let mut r = [0u8; 4];
    s.read_exact(&mut r)?;
    Ok(u32::from_le_bytes(r))
}

/// Set a property through the legacy `PROP_MSG_SETPROP` protocol (fixed 32/92 byte fields, no
/// reply: success is the service closing the connection).
pub fn set_property_legacy(socket: &Path, name: &str, value: &str) -> io::Result<()> {
    let mut s = UnixStream::connect(socket)?;
    s.set_read_timeout(Some(Duration::from_millis(250)))?;
    let mut msg = [0u8; 4 + 32 + 92];
    msg[..4].copy_from_slice(&PROP_MSG_SETPROP.to_le_bytes());
    let n = name.len().min(31);
    msg[4..4 + n].copy_from_slice(&name.as_bytes()[..n]);
    let v = value.len().min(91);
    msg[36..36 + v].copy_from_slice(&value.as_bytes()[..v]);
    s.write_all(&msg)?;
    // wait for the close (poll for POLLHUP in bionic; a read returning 0 here)
    let mut b = [0u8; 1];
    match s.read(&mut b) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => Ok(()),
        Err(e) => Err(e),
    }
}
