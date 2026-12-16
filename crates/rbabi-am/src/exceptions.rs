//! Exceptions that cross the binder boundary as `Parcelable`s, and the `ComponentName` return
//! conventions of `startService`.
//!
//! ## `Parcel.writeException` for a Parcelable exception (`os/Parcel.java:3130-3166`, `getExceptionCode` :3185)
//!
//! An exception that is a `Parcelable` whose class is loaded by the boot class loader gets code `EX_PARCELABLE` (-9)
//! (this test is checked **before** the `IllegalStateException` one, so `ForegroundServiceStartNotAllowedException`,
//! an `IllegalStateException` subclass, still travels as itself). The reply starts with:
//!
//! ```text
//!   int32 -9                      (EX_PARCELABLE)
//!   String16 e.getMessage()
//!   int32 0                       (no remote stack trace; the stack-trace header is only written with sParcelExceptionStackTrace)
//!   int32 size                    bytes from this word to the end of the parcelable (it counts itself)
//!   String16 class name           writeParcelable -> writeParcelableCreator: p.getClass().getName()
//!   String16 e.getMessage()       the exception's own writeToParcel: dest.writeString(getMessage())
//! ```
//!
//! and **no return value**. The reader (`createExceptionOrNull`, :3366): `readInt() > 0` then `readParcelable(boot
//! loader, Exception.class)`. The four exceptions `ActiveServices` throws that are Parcelable:
//! `ForegroundServiceStartNotAllowedException`, `MissingForegroundServiceTypeException`,
//! `InvalidForegroundServiceTypeException` (all `android.app`, `String`-only parcel) and
//! `StartForegroundCalledOnStoppedServiceException`.
//!
//! ## `startService` return conventions (`ContextImpl.startServiceCommon`, `ContextImpl.java:2094-2111`)
//!
//! A returned `ComponentName` whose package is `"!"` becomes `SecurityException("Not allowed to start service ...
//! without permission " + className)`, `"!!"` becomes `SecurityException("Unable to start service ...: " + className)`,
//! `"?"` becomes `ServiceStartNotAllowedException.newInstance(requireForeground, "Not allowed to start service ...: " +
//! className)`. `null` means the service does not exist.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Status};
use rbabi_intent::ComponentName;

/// Class names of the Parcelable exceptions (`Class.getName()`).
pub const FGS_START_NOT_ALLOWED: &str = "android.app.ForegroundServiceStartNotAllowedException";
pub const MISSING_FGS_TYPE: &str = "android.app.MissingForegroundServiceTypeException";
pub const INVALID_FGS_TYPE: &str = "android.app.InvalidForegroundServiceTypeException";
pub const START_FOREGROUND_ON_STOPPED_SERVICE: &str = "android.app.StartForegroundCalledOnStoppedServiceException";

/// Writes a Parcelable-exception reply (nothing else must follow it in `reply`).
pub fn write_parcelable_exception(reply: &mut Parcel, class_name: &str, message: &str) {
    reply.write_i32(EX_PARCELABLE);
    reply.write_string16(Some(message));
    reply.write_i32(0);
    let start = reply.begin_parcelable();
    reply.write_string16(Some(class_name));
    reply.write_string16(Some(message));
    reply.end_parcelable(start);
}

/// Reads the part after the common exception header (`Status::read_header` already consumed the code, message
/// and the stack-trace word and returned `Exception { code: EX_PARCELABLE, .. }`): `(class name, message)`.
pub fn read_parcelable_exception_payload(reply: &mut Parcel) -> PResult<(String, String)> {
    let size = reply.read_i32()?;
    if size <= 0 {
        return Err(BAD_VALUE);
    }
    let class = reply.read_string16()?.ok_or(UNEXPECTED_NULL)?;
    let msg = reply.read_string16()?.unwrap_or_default();
    Ok((class, msg))
}

/// Convenience: the whole reply for a Parcelable exception as a `Status`-independent helper.
pub fn parcelable_exception_reply(class_name: &str, message: &str) -> Parcel {
    let mut r = Parcel::new();
    write_parcelable_exception(&mut r, class_name, message);
    r
}

/// What `startService` answers, before it is squeezed into a `ComponentName` return value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartServiceReturn {
    Started { package: String, class: String },
    /// `null`.
    NotFound,
    /// `("!", message)`.
    Security(String),
    /// `("?", message)`.
    NotAllowed(String),
    /// `("!!", message)`.
    SystemRefused(String),
}

impl StartServiceReturn {
    /// The `ComponentName` AMS returns.
    pub fn component(&self) -> Option<ComponentName> {
        match self {
            StartServiceReturn::Started { package, class } => Some(ComponentName::new(package.clone(), class.clone())),
            StartServiceReturn::NotFound => None,
            StartServiceReturn::Security(m) => Some(ComponentName::new("!", m.clone())),
            StartServiceReturn::NotAllowed(m) => Some(ComponentName::new("?", m.clone())),
            StartServiceReturn::SystemRefused(m) => Some(ComponentName::new("!!", m.clone())),
        }
    }
    /// What `ContextImpl.startServiceCommon` makes of a returned component (for tests and for the shell's own client).
    pub fn interpret(cn: &ComponentName) -> Option<&'static str> {
        match cn.package_name() {
            "!" | "!!" => Some("SecurityException"),
            "?" => Some("ServiceStartNotAllowedException"),
            _ => None,
        }
    }
}

/// The exceptions of `ProcError`-like service errors as a reply (non-Parcelable ones are plain `Status` exceptions).
pub fn exception_reply(reply: &mut Parcel, e: &ServiceException) {
    match e {
        ServiceException::Plain(s) => s.write_header(reply),
        ServiceException::Parcelable { class, message } => write_parcelable_exception(reply, class, message),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceException {
    Plain(Status),
    Parcelable { class: &'static str, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parcelable_exception_golden_bytes() {
        // Derived from Parcel.writeException (Parcel.java:3130-3166) for code EX_PARCELABLE:
        //   -9 | String16 msg | 0 (no stack trace) | size | String16 class | String16 msg
        let mut r = Parcel::new();
        write_parcelable_exception(&mut r, FGS_START_NOT_ALLOWED, "no");
        let w: Vec<i32> = r.data().chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(w[0], -9);
        assert_eq!(w[1], 2); // "no": length in UTF-16 units
        assert_eq!(w[2], 0x006e | (0x006f << 16)); // 'n', 'o'
        assert_eq!(w[3], 0); // NUL + padding
        assert_eq!(w[4], 0, "no stack trace header");
        // the size word counts itself: 4 + class name String16 (4 + (53 + 1) * 2) + message String16 (12)
        assert_eq!(FGS_START_NOT_ALLOWED.len(), 53);
        assert_eq!(w[5], 4 + (4 + 108) + 12);
        assert_eq!(w[6], 53);
        assert_eq!(r.data_size(), 5 * 4 + w[5] as usize);
    }

    #[test]
    fn client_side_reads_it_back() {
        let mut r = parcelable_exception_reply(MISSING_FGS_TYPE, "type!");
        r.rewind();
        let e = Status::read_header(&mut r).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_PARCELABLE));
        let (class, msg) = read_parcelable_exception_payload(&mut r).unwrap();
        assert_eq!(class, MISSING_FGS_TYPE);
        assert_eq!(msg, "type!");
        assert_eq!(r.data_avail(), 0);
    }

    #[test]
    fn start_service_conventions() {
        assert_eq!(StartServiceReturn::NotFound.component(), None);
        let s = StartServiceReturn::Security("p.PERM".into()).component().unwrap();
        assert_eq!((s.package_name(), s.class_name()), ("!", "p.PERM"));
        assert_eq!(StartServiceReturn::interpret(&s), Some("SecurityException"));
        let n = StartServiceReturn::NotAllowed("app is in background uid".into()).component().unwrap();
        assert_eq!(n.package_name(), "?");
        assert_eq!(StartServiceReturn::interpret(&n), Some("ServiceStartNotAllowedException"));
        let x = StartServiceReturn::SystemRefused("m".into()).component().unwrap();
        assert_eq!(x.package_name(), "!!");
        let ok = StartServiceReturn::Started { package: "a".into(), class: "a.S".into() }.component().unwrap();
        assert_eq!(StartServiceReturn::interpret(&ok), None);
    }
}
