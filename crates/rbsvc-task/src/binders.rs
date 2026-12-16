//! The small binder objects the service creates: activity tokens, the per-record auxiliary tokens of a
//! `LaunchActivityItem`, `IWindowContainerToken`s, `IAppTask`s.

use std::sync::Arc;

use rbbinder::{Parcel, Remotable, SpIBinder, StatusT};
use rbbinder::status::*;

/// A plain `android.os.Binder` used as a token: it only has an identity (what the WM and the app compare).
pub struct PlainBinder {
    descriptor: String,
}

impl PlainBinder {
    /// A new token binder.
    pub fn new_binder(descriptor: &str) -> SpIBinder {
        SpIBinder::Local(Arc::new(PlainBinder { descriptor: descriptor.to_string() }) as Arc<dyn Remotable>)
    }
}

impl Remotable for PlainBinder {
    fn descriptor(&self) -> String {
        self.descriptor.clone()
    }
    fn on_transact(&self, _code: u32, _data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        UNKNOWN_TRANSACTION
    }
}

/// The identity of a local binder (the key of the token table).
pub fn local_key(b: &SpIBinder) -> Option<u64> {
    match b {
        SpIBinder::Local(l) => Some(rbbinder::binder::local_id(l)),
        SpIBinder::Remote(_) => None,
    }
}
