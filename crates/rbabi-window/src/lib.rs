//! Android 16 QPR2 wire layouts for the window manager as seen by apps, and the
//! SurfaceFlinger client protocol. See docs/abi/android16/window.md and
//! docs/abi/android16/surfaceflinger-client.md.

pub mod a11y;
pub mod codes;
pub mod display;
pub mod geometry;
pub mod input_message;
pub mod insets;
pub mod layout_params;
pub mod relayout;
pub mod session;
pub mod sf;
pub mod surface;
pub mod util;
