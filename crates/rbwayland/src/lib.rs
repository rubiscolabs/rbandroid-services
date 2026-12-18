//! `rbwayland`: rbsf's [`rbsf::host::Host`] on top of the Wayland client protocol, so Android windows reach the
//! Rubisco compositor (`rbcomposite`) as real windows. Replaces Waydroid's hwcomposer.
//!
//! * [`proto`], [`wire`], [`conn`]: a small hand-written Wayland client (tables generated from the protocol XMLs).
//! * [`geom`]: snapshot geometry to subsurface / viewport requests.
//! * [`api`]: the seams the system process plugs in ([`api::WindowDirectory`], the sinks, [`api::SfSink`]).
//! * [`runner`]: [`channel`] / [`runner::WaylandHost`] / [`runner::Handle`], the dispatch thread.
//!
//! Design, thread model, failure modes and what is missing: `docs/core/rbwayland.md`.

pub mod api;
pub(crate) mod capture;
pub mod conn;
pub mod data;
pub mod decor;
pub mod font;
pub mod geom;
pub mod input;
pub mod pipchrome;
pub mod presenter;
pub mod proto;
pub mod runner;
pub mod splash;
pub mod wire;
pub mod yuvconv;

pub use api::*;
pub use data::{DataCaps, DataMode, DataSink, DataSource, OfferInfo, ReadError, Selection, StaticSource};
pub use input::{InputEvent, InputSink};
pub use runner::{channel, DataHandle, Handle, Link, WaylandHost};
pub use splash::{SplashImage, StartingContent};

/// `RBWAYLAND_DEBUG=1` prints what the dispatch thread does.
pub(crate) fn debug_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RBWAYLAND_DEBUG").is_some())
}
