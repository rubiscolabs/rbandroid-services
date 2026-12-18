//! `rbbinder`: userspace for the Linux binder driver, in Rust, with no libbinder.
//!
//! - [`sys`]: the kernel ABI.
//! - [`Parcel`]: Android's wire format.
//! - [`SpIBinder`], [`Remotable`]: local services and remote proxies.
//! - [`ProcessState`]: a connection to a driver, looper threads, reference counts, death notifications.
//! - [`binderfs`]: making devices in a binderfs mount.

pub mod binder;
pub mod binderfs;
pub mod parcel;
pub mod parcel_edit;
pub mod parcelable;
pub mod proc;
pub mod shellcmd;
pub mod status;
pub mod sys;

pub use binder::{
    DeathRecipient, FnService, Proxy, Remotable, SpIBinder, WpIBinder, FIRST_CALL_TRANSACTION,
    FLAG_ONEWAY, STABILITY_SYSTEM, STABILITY_UNDECLARED, STABILITY_VENDOR, STABILITY_VINTF,
};
pub use parcel::{PResult, Parcel};
pub use parcelable::Parcelable;
pub use proc::{
    calling_pid, calling_uid, clear_calling_identity, restore_calling_identity, with_calling_identity,
    CallingIdentity,
    ProcessState,
};
pub use status::{Result, Status, StatusT};
