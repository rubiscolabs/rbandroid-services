//! Errors: each variant is the Java exception the real service throws back through binder.

use std::fmt;

/// The Java exception class a failed call maps to on the wire
/// (`Status::fromExceptionCode` in the adapter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionKind {
    /// `java.lang.IllegalArgumentException` (EX_ILLEGAL_ARGUMENT)
    IllegalArgument,
    /// `java.lang.SecurityException` (EX_SECURITY)
    Security,
    /// `java.lang.IllegalStateException` (EX_ILLEGAL_STATE)
    IllegalState,
    /// `java.lang.NullPointerException` (EX_NULL_POINTER)
    NullPointer,
}

/// A failed service call: exception kind plus the exact message Android would carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyError {
    pub kind: ExceptionKind,
    pub message: String,
}

impl NotifyError {
    pub fn illegal_argument(msg: impl Into<String>) -> Self {
        Self { kind: ExceptionKind::IllegalArgument, message: msg.into() }
    }
    pub fn security(msg: impl Into<String>) -> Self {
        Self { kind: ExceptionKind::Security, message: msg.into() }
    }
    pub fn illegal_state(msg: impl Into<String>) -> Self {
        Self { kind: ExceptionKind::IllegalState, message: msg.into() }
    }
    pub fn null_pointer(msg: impl Into<String>) -> Self {
        Self { kind: ExceptionKind::NullPointer, message: msg.into() }
    }
}

impl fmt::Display for NotifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let k = match self.kind {
            ExceptionKind::IllegalArgument => "java.lang.IllegalArgumentException",
            ExceptionKind::Security => "java.lang.SecurityException",
            ExceptionKind::IllegalState => "java.lang.IllegalStateException",
            ExceptionKind::NullPointer => "java.lang.NullPointerException",
        };
        write!(f, "{k}: {}", self.message)
    }
}

impl std::error::Error for NotifyError {}

pub type NResult<T> = Result<T, NotifyError>;
