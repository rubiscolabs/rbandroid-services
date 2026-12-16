//! Android 16 QPR2 wire layouts of the notification parcelables.
pub mod bitmap;
pub mod channel;
pub mod convert;
pub mod extras;
pub mod icon;
pub mod keys;
pub mod media;
pub mod notification;
pub mod person;
pub mod ranking;
pub mod region;
pub mod sbn;
pub mod remoteviews;
pub mod text;
pub mod util;
pub mod zen;

pub use util::{AbiError, AbiResult, last_error, take_write_error};
