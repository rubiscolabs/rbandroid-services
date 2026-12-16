//! Android system properties in Rust.
//!
//! Android's `init` (and its property service) is not run in this project; our own init has to
//! provide system properties exactly as bionic's `libc` expects them:
//!
//! * [`area`], [`info`], [`props`]: the shared-memory format of `/dev/__properties__` (one
//!   `prop_area` file per SELinux context, `properties_serial`, and the serialized `property_info`
//!   trie), with a writer ([`SystemProperties`]) and a reader ([`PropertyReader`]).
//! * [`service`]: the `property_service` unix socket (`PROP_MSG_SETPROP`, `PROP_MSG_SETPROP2`),
//!   the rules init applies (`ro.` write-once, `ctl.*`, `persist.*`, `sys.powerctl`), a permission
//!   policy keyed on `SO_PEERCRED`, and change hooks.
//! * [`load`], [`boot`]: `build.prop` loading in init's partition order, kernel command line and
//!   bootconfig import, derived properties.
//! * [`client`]: a `__system_property_set` equivalent.
//!
//! See `docs/PROPS.md`.

pub mod area;
pub mod boot;
pub mod client;
pub mod info;
pub mod load;
pub mod props;
pub mod service;
pub mod types;

pub use area::{PA_SIZE, PROP_AREA_MAGIC, PROP_AREA_VERSION, PROP_VALUE_MAX};
pub use info::{PropertyInfoArea, PropertyInfoEntry};
pub use props::{Property, PropertyReader, SystemProperties};
pub use service::{Cred, Policy, PropertyService, ServiceConfig};

use std::fmt;
use std::io;

/// `PROP_SUCCESS` and the `PROP_ERROR_*` codes of `<sys/system_properties.h>`.
pub mod code {
    pub const PROP_SUCCESS: u32 = 0;
    pub const PROP_ERROR_READ_CMD: u32 = 0x0004;
    pub const PROP_ERROR_READ_DATA: u32 = 0x0008;
    pub const PROP_ERROR_READ_ONLY_PROPERTY: u32 = 0x000B;
    pub const PROP_ERROR_INVALID_NAME: u32 = 0x0010;
    pub const PROP_ERROR_INVALID_VALUE: u32 = 0x0014;
    pub const PROP_ERROR_PERMISSION_DENIED: u32 = 0x0018;
    pub const PROP_ERROR_INVALID_CMD: u32 = 0x001B;
    pub const PROP_ERROR_HANDLE_CONTROL_MESSAGE: u32 = 0x0020;
    pub const PROP_ERROR_SET_FAILED: u32 = 0x0024;
    /// Legacy protocol message (fixed 128 byte struct, no reply).
    pub const PROP_MSG_SETPROP: u32 = 1;
    /// Current protocol message (length prefixed strings, u32 reply).
    pub const PROP_MSG_SETPROP2: u32 = 0x0002_0001;
}

/// Errors of the property store.
#[derive(Debug)]
pub enum PropError {
    InvalidName,
    ValueTooLong,
    /// An `ro.*` property that is already set (or a long value, which can never change).
    ReadOnly,
    /// The property already exists (`add`).
    Exists,
    NotFound,
    /// The name maps to no context/area.
    NoContext,
    /// The area is full (128 KiB).
    NoSpace,
    /// Inconsistent data in a shared area.
    Corrupt,
    BadContexts(String),
    Io(io::Error),
}

impl fmt::Display for PropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PropError::InvalidName => write!(f, "invalid property name"),
            PropError::ValueTooLong => write!(f, "property value too long"),
            PropError::ReadOnly => write!(f, "read-only property"),
            PropError::Exists => write!(f, "property already exists"),
            PropError::NotFound => write!(f, "property not found"),
            PropError::NoContext => write!(f, "no property area for this name"),
            PropError::NoSpace => write!(f, "property area is full"),
            PropError::Corrupt => write!(f, "corrupt property area"),
            PropError::BadContexts(s) => write!(f, "bad property contexts: {s}"),
            PropError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PropError {}

impl From<io::Error> for PropError {
    fn from(e: io::Error) -> Self {
        PropError::Io(e)
    }
}
