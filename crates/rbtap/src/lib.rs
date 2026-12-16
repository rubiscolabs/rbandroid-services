//! `rbtap`: observing real binder conversations.
//!
//! * [`ptrace`] + [`observe`]: `rbtrace`, a ptrace tracer that records every binder transaction of
//!   an unmodified process tree (the real Android userland) into a [`rec::Recording`].
//! * [`tap`]: a man-in-the-middle proxy (`TapNode`) a service manager can hand out instead of the
//!   real binder; logs and forwards every call and wraps every binder object it sees.
//! * [`decode`]: pretty-printing of recordings, interface/method names.
//! * [`replay`]: feeds recorded requests to a `Remotable` under test and compares replies.
//!
//! Design, formats and honest limits: `docs/core/rbtap.md`.

pub mod decode;
pub mod json;
pub mod minism;
pub mod observe;
pub mod ptrace;
pub mod rec;
pub mod replay;
pub mod tap;

pub use rec::{Blob, Call, CallReply, Event, Kind, Recording, Side};
