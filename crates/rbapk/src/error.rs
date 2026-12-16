//! Error type shared by every module of the crate.

use std::fmt;

/// Everything that can go wrong while reading an APK. All parsers return this
/// instead of panicking on malformed input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// I/O error from the underlying file.
    Io(String),
    /// Malformed or unsupported ZIP structure.
    Zip(String),
    /// Malformed binary XML.
    Axml(String),
    /// Malformed `resources.arsc`.
    Arsc(String),
    /// Malformed or semantically invalid `AndroidManifest.xml`.
    Manifest(String),
    /// Malformed signature structure (signing block, PKCS#7, X.509).
    Signature(String),
    /// A named entry or resource does not exist.
    NotFound(String),
    /// A valid but unsupported feature (compression method, algorithm...).
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (k, m) = match self {
            Error::Io(m) => ("io", m),
            Error::Zip(m) => ("zip", m),
            Error::Axml(m) => ("axml", m),
            Error::Arsc(m) => ("arsc", m),
            Error::Manifest(m) => ("manifest", m),
            Error::Signature(m) => ("signature", m),
            Error::NotFound(m) => ("not found", m),
            Error::Unsupported(m) => ("unsupported", m),
        };
        write!(f, "{k}: {m}")
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

/// Little-endian bounds-checked reader over a byte slice. Every accessor returns an
/// error built by `mk` (one of the `Error` constructors) instead of panicking.
#[derive(Clone, Copy)]
pub(crate) struct Rd<'a> {
    pub d: &'a [u8],
    mk: fn(String) -> Error,
}

impl<'a> Rd<'a> {
    pub fn new(d: &'a [u8], mk: fn(String) -> Error) -> Self {
        Rd { d, mk }
    }
    pub fn err<T>(&self, m: impl Into<String>) -> Result<T> {
        Err((self.mk)(m.into()))
    }
    pub fn slice(&self, off: usize, len: usize) -> Result<&'a [u8]> {
        match off.checked_add(len) {
            Some(end) if end <= self.d.len() => Ok(&self.d[off..end]),
            _ => self.err(format!(
                "read of {len} bytes at {off} out of bounds (len {})",
                self.d.len()
            )),
        }
    }
    pub fn sub(&self, off: usize, len: usize) -> Result<Rd<'a>> {
        Ok(Rd {
            d: self.slice(off, len)?,
            mk: self.mk,
        })
    }
    pub fn u8(&self, off: usize) -> Result<u8> {
        Ok(self.slice(off, 1)?[0])
    }
    pub fn u16(&self, off: usize) -> Result<u16> {
        let s = self.slice(off, 2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    pub fn u32(&self, off: usize) -> Result<u32> {
        let s = self.slice(off, 4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn u64(&self, off: usize) -> Result<u64> {
        let s = self.slice(off, 8)?;
        let mut b = [0u8; 8];
        b.copy_from_slice(s);
        Ok(u64::from_le_bytes(b))
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

/// SHA-256 of `b` as lowercase hex (certificate fingerprints).
pub fn hex_digest(b: &[u8]) -> String {
    hex(&crate::crypto::sha256(b))
}
