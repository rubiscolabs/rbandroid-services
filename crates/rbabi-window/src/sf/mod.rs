//! SurfaceFlinger client protocol types (Android 16 QPR2): what a Rust window manager writes to
//! create layers (`ISurfaceComposerClient.createSurface`) and change them
//! (`ISurfaceComposer::setTransactionState`), and what it reads back (display info, transaction
//! callbacks). See docs/abi/android16/surfaceflinger-client.md.

pub mod display;
pub mod layer_state;
pub mod transaction;
pub mod types;
pub mod window_info;

pub use display::*;
pub use layer_state::*;
pub use transaction::*;
pub use types::*;
pub use window_info::*;
