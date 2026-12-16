//! Identity types. The adapter owns the mapping from binder objects to these ids.

use std::fmt;

macro_rules! id64 {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u64);
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}#{}", stringify!($name), self.0)
            }
        }
    };
}

id64!(/// An `IWindowSession` (one per client process connection, `Session`).
    SessionId);
id64!(/// An `IWindow` client callback (the identity of one `ViewRootImpl`): the window id.
    WindowId);
id64!(/// A window/activity `IBinder` token (`WindowToken.token`).
    TokenId);
id64!(/// A SurfaceFlinger layer the Host created for a window (`WindowSurfaceController`).
    LayerId);
id64!(/// An `IDisplayManagerCallback` registration (keyed by the caller pid like the real service).
    CallbackId);

/// Android task id (`Task.mTaskId`); one task = one Rubisco shell window.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct TaskId(pub i32);

/// `Display` id.
pub type DisplayId = i32;
