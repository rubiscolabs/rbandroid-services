//! Binder object identity: how an `IBinder` becomes the plain integer rbwm uses
//! (`WindowId`, `TokenId`, `CallbackId`...).
//!
//! * a local object (ours: activity tokens created by the task manager, the input-channel
//!   token, test binders) is the address of its allocation (`rbbinder::binder::local_id`);
//! * a remote object (the app's `IWindow`, its window-context tokens, callbacks) is
//!   `1 << 63 | (process-state tag << 32) | handle`. Within one `ProcessState` the driver gives
//!   the same handle to the same remote node for as long as a proxy for it is alive, so **the
//!   registry must keep the `SpIBinder` of everything it keys by id** (it does: windows,
//!   tokens, callbacks). The process-state tag only matters for tests that open several
//!   `ProcessState`s in one OS process.
//!
//! Local ids are user-space addresses (below 2^47), so the two ranges never meet.

use std::sync::Arc;

use rbbinder::SpIBinder;
use rbwm::{CallbackId, TokenId, WindowId};

const REMOTE_BIT: u64 = 1 << 63;

/// The identity of a binder object.
pub fn binder_id(b: &SpIBinder) -> u64 {
    match b {
        SpIBinder::Local(l) => rbbinder::binder::local_id(l),
        SpIBinder::Remote(p) => {
            let tag = (Arc::as_ptr(p.process()) as usize as u64 >> 4) & 0x3fff_ffff;
            REMOTE_BIT | (tag << 32) | p.handle() as u64
        }
    }
}

/// `IWindow` binder -> window id.
pub fn window_id(b: &SpIBinder) -> WindowId {
    WindowId(binder_id(b))
}

/// Any token binder -> token id (a sub-window's token is its parent window's `IWindow`, so
/// `TokenId(x)` and `WindowId(x)` name the same binder, as rbwm documents).
pub fn token_id(b: &SpIBinder) -> TokenId {
    TokenId(binder_id(b))
}

pub fn callback_id(b: &SpIBinder) -> CallbackId {
    CallbackId(binder_id(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::binder::FnService;

    fn noop(_: u32, _: &mut rbbinder::Parcel, _: &mut rbbinder::Parcel, _: u32) -> i32 {
        0
    }

    #[test]
    fn local_ids_are_stable_and_distinct() {
        let mk = || SpIBinder::new_local(FnService { descriptor: "x".into(), f: noop as fn(u32, &mut rbbinder::Parcel, &mut rbbinder::Parcel, u32) -> i32 });
        let a = mk();
        let b = mk();
        assert_eq!(binder_id(&a), binder_id(&a.clone()));
        assert_ne!(binder_id(&a), binder_id(&b));
        assert_eq!(binder_id(&a) & REMOTE_BIT, 0);
        assert_eq!(window_id(&a).0, token_id(&a).0);
    }
}
