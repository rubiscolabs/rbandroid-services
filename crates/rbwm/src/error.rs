//! Errors the binder adapter maps to Java exceptions.

use std::fmt;

/// Failure of a window-manager call. `IllegalArgument`/`IllegalState`/`Security` are
/// the exceptions `WindowManagerService`/`DisplayManagerService` throw across binder.
#[derive(Clone, Debug, PartialEq)]
pub enum WmError {
    /// `IllegalArgumentException`.
    IllegalArgument(String),
    /// `IllegalStateException`.
    IllegalState(String),
    /// `SecurityException`.
    Security(String),
}

impl fmt::Display for WmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WmError::IllegalArgument(s) => write!(f, "IllegalArgumentException: {s}"),
            WmError::IllegalState(s) => write!(f, "IllegalStateException: {s}"),
            WmError::Security(s) => write!(f, "SecurityException: {s}"),
        }
    }
}

impl std::error::Error for WmError {}
