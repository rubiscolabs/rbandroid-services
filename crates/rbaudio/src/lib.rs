//! rbaudio: the Android 16 audio HAL in Rust. See docs/core/rbaudio.md.
pub mod fmq;
pub mod types;
pub mod wire;
pub mod module;
pub mod backend;
pub mod stream;
pub mod driver;
pub mod worker;
pub mod engine;
pub mod xml;
pub mod descriptor;
pub mod service;
pub mod client;
pub mod host;
