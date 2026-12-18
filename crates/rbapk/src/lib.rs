//! `rbapk`: read Android APKs without any Android code.
//!
//! See `README.md` for the API overview and what is verified.

pub mod apk;
pub mod arsc;
pub mod axml;
pub mod config;
pub mod crypto;
pub mod der;
pub mod dex;
pub mod error;
pub mod manifest;
pub mod native;
pub mod pool;
pub mod sign;
pub mod theme;
pub mod value;
pub mod zip;

pub use apk::Apk;
pub use arsc::{ResourceSet, ResourceTable};
pub use axml::XmlDocument;
pub use config::Config;
pub use error::{Error, Result};
pub use manifest::ApkManifest;
pub use sign::{Scheme, SigningInfo, signatures};
pub use value::Value;
