//! `android::status_t` codes and the AIDL `binder::Status` (exception) wire format.

use crate::parcel::Parcel;

pub type StatusT = i32;

pub const OK: StatusT = 0;
pub const UNKNOWN_ERROR: StatusT = i32::MIN;
pub const NO_MEMORY: StatusT = -libc::ENOMEM;
pub const INVALID_OPERATION: StatusT = -libc::ENOSYS;
pub const BAD_VALUE: StatusT = -libc::EINVAL;
pub const BAD_TYPE: StatusT = i32::MIN + 1;
pub const NAME_NOT_FOUND: StatusT = -libc::ENOENT;
pub const PERMISSION_DENIED: StatusT = -libc::EPERM;
pub const NO_INIT: StatusT = -libc::ENODEV;
pub const ALREADY_EXISTS: StatusT = -libc::EEXIST;
pub const DEAD_OBJECT: StatusT = -libc::EPIPE;
pub const FAILED_TRANSACTION: StatusT = i32::MIN + 2;
pub const BAD_INDEX: StatusT = -libc::EOVERFLOW;
pub const NOT_ENOUGH_DATA: StatusT = -libc::ENODATA;
pub const WOULD_BLOCK: StatusT = -libc::EWOULDBLOCK;
pub const TIMED_OUT: StatusT = -libc::ETIMEDOUT;
pub const UNKNOWN_TRANSACTION: StatusT = -libc::EBADMSG;
pub const FDS_NOT_ALLOWED: StatusT = i32::MIN + 7;
pub const UNEXPECTED_NULL: StatusT = i32::MIN + 8;

// `binder::Status::Exception`
pub const EX_NONE: i32 = 0;
pub const EX_SECURITY: i32 = -1;
pub const EX_BAD_PARCELABLE: i32 = -2;
pub const EX_ILLEGAL_ARGUMENT: i32 = -3;
pub const EX_NULL_POINTER: i32 = -4;
pub const EX_ILLEGAL_STATE: i32 = -5;
pub const EX_NETWORK_MAIN_THREAD: i32 = -6;
pub const EX_UNSUPPORTED_OPERATION: i32 = -7;
pub const EX_SERVICE_SPECIFIC: i32 = -8;
pub const EX_PARCELABLE: i32 = -9;
/// Java's `Parcel.EX_HAS_REPLY_HEADER`: a reply carries a header before the exception code.
pub const EX_HAS_REPLY_HEADER: i32 = -128;
pub const EX_TRANSACTION_FAILED: i32 = -129;
/// Java's `Parcel.EX_HAS_NOTED_APPOPS_REPLY_HEADER`: app-ops noted during the call, prefixed to the reply.
pub const EX_HAS_NOTED_APPOPS_REPLY_HEADER: i32 = -127;

pub fn status_name(s: StatusT) -> &'static str {
    match s {
        OK => "OK",
        UNKNOWN_ERROR => "UNKNOWN_ERROR",
        NO_MEMORY => "NO_MEMORY",
        INVALID_OPERATION => "INVALID_OPERATION",
        BAD_VALUE => "BAD_VALUE",
        BAD_TYPE => "BAD_TYPE",
        NAME_NOT_FOUND => "NAME_NOT_FOUND",
        PERMISSION_DENIED => "PERMISSION_DENIED",
        NO_INIT => "NO_INIT",
        ALREADY_EXISTS => "ALREADY_EXISTS",
        DEAD_OBJECT => "DEAD_OBJECT",
        FAILED_TRANSACTION => "FAILED_TRANSACTION",
        BAD_INDEX => "BAD_INDEX",
        NOT_ENOUGH_DATA => "NOT_ENOUGH_DATA",
        WOULD_BLOCK => "WOULD_BLOCK",
        TIMED_OUT => "TIMED_OUT",
        UNKNOWN_TRANSACTION => "UNKNOWN_TRANSACTION",
        FDS_NOT_ALLOWED => "FDS_NOT_ALLOWED",
        UNEXPECTED_NULL => "UNEXPECTED_NULL",
        _ => "?",
    }
}

/// A binder call's outcome other than success: a transport error or an
/// exception the callee wrote into the reply parcel (what Java throws).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Transport(StatusT),
    Exception { code: i32, message: String },
    ServiceSpecific { code: i32, message: String },
}

pub type Result<T> = std::result::Result<T, Status>;

impl Status {
    pub fn security(msg: impl Into<String>) -> Self {
        Status::Exception { code: EX_SECURITY, message: msg.into() }
    }
    pub fn illegal_argument(msg: impl Into<String>) -> Self {
        Status::Exception { code: EX_ILLEGAL_ARGUMENT, message: msg.into() }
    }
    pub fn null_pointer(msg: impl Into<String>) -> Self {
        Status::Exception { code: EX_NULL_POINTER, message: msg.into() }
    }
    pub fn illegal_state(msg: impl Into<String>) -> Self {
        Status::Exception { code: EX_ILLEGAL_STATE, message: msg.into() }
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Status::Exception { code: EX_UNSUPPORTED_OPERATION, message: msg.into() }
    }
    pub fn service_specific(code: i32, msg: impl Into<String>) -> Self {
        Status::ServiceSpecific { code, message: msg.into() }
    }
    pub fn transport(&self) -> Option<StatusT> {
        match self {
            Status::Transport(s) => Some(*s),
            _ => None,
        }
    }
    pub fn exception_code(&self) -> Option<i32> {
        match self {
            Status::Exception { code, .. } => Some(*code),
            Status::ServiceSpecific { .. } => Some(EX_SERVICE_SPECIFIC),
            _ => None,
        }
    }

    /// Writes the reply header the callee puts before the return value: for an
    /// error, the exception that Java's `Parcel.readException` will throw.
    /// (Transport errors can't be written: they are the transaction's status; callers must use
    /// [`Status::into_reply`] / `rbaidl::rt::stub_err`. A transport error that reaches here is a BUG of the
    /// caller: it would be seen by the Java client as `RuntimeException: Unknown exception code: -129`
    /// (EX_TRANSACTION_FAILED) with no hint of the cause. It is logged loudly, and panics when
    /// `RB_STRICT_TRANSPORT=1`.)
    pub fn write_header(&self, reply: &mut Parcel) {
        match self {
            Status::Transport(s) => {
                eprintln!(
                    "rbbinder: BUG: transport error {} ({}) written as an EX_TRANSACTION_FAILED reply header \
                     (a handler read bad/short arguments? wrong AIDL signature?)\n{}",
                    s,
                    status_name(*s),
                    std::backtrace::Backtrace::force_capture()
                );
                if std::env::var_os("RB_STRICT_TRANSPORT").is_some_and(|v| v == "1") {
                    panic!("transport error {s} written as a reply header");
                }
                reply.write_i32(EX_TRANSACTION_FAILED)
            }
            Status::Exception { code, message } => {
                reply.write_i32(*code);
                reply.write_string16(Some(message.as_str()));
                reply.write_i32(0); // remote stack trace header size
            }
            Status::ServiceSpecific { code, message } => {
                reply.write_i32(EX_SERVICE_SPECIFIC);
                reply.write_string16(Some(message.as_str()));
                reply.write_i32(0);
                reply.write_i32(*code);
            }
        }
    }

    /// What a stub does with an error of its handler: exceptions go into the reply (and the transaction
    /// succeeds); a transport error is the status of the transaction (never a reply header).
    pub fn into_reply(self, reply: &mut Parcel, oneway: bool) -> StatusT {
        match self {
            Status::Transport(s) => {
                eprintln!("rbbinder: handler failed with transport error {} ({}): bad arguments?", s, status_name(s));
                s
            }
            other => {
                if !oneway {
                    let mut r2 = Parcel::new();
                    other.write_header(&mut r2);
                    *reply = r2;
                }
                OK
            }
        }
    }

    /// The reply header for success: a zero.
    pub fn write_ok(reply: &mut Parcel) {
        reply.write_i32(EX_NONE);
    }

    /// Reads a reply header (client side). `Ok(())` = no exception; the return
    /// value, if any, follows in the parcel.
    pub fn read_header(reply: &mut Parcel) -> Result<()> {
        let mut code = reply.read_i32().map_err(Status::Transport)?;
        // Parcel.readExceptionCode: first the noted-appops header (AppOpsManager.prefixParcelWithAppOpsIfNeeded:
        // size word counted from itself, then the records: skip it by size), then the real code.
        if code == EX_HAS_NOTED_APPOPS_REPLY_HEADER {
            let start = reply.data_position();
            let size = reply.read_i32().map_err(Status::Transport)?;
            if size < 4 {
                return Err(Status::Transport(BAD_VALUE));
            }
            reply.set_data_position(start + size as usize).map_err(Status::Transport)?;
            code = reply.read_i32().map_err(Status::Transport)?;
        }
        if code == EX_HAS_REPLY_HEADER {
            // The strict-mode "fat" header: size (from itself) + violations. It is only used when
            // there is no exception, and NO exception code follows it: the return value does.
            let start = reply.data_position();
            let size = reply.read_i32().map_err(Status::Transport)?;
            if size < 4 {
                return Err(Status::Transport(BAD_VALUE));
            }
            reply.set_data_position(start + size as usize).map_err(Status::Transport)?;
            return Ok(());
        }
        if code == EX_NONE {
            return Ok(());
        }
        let message = reply.read_string16().map_err(Status::Transport)?.unwrap_or_default();
        // Remote stack trace header: size in bytes of data to skip (it includes the int itself).
        let trace_start = reply.data_position();
        let trace_size = reply.read_i32().map_err(Status::Transport)?;
        if trace_size > 4 {
            reply
                .set_data_position(trace_start + trace_size as usize)
                .map_err(Status::Transport)?;
        }
        if code == EX_SERVICE_SPECIFIC {
            let sc = reply.read_i32().map_err(Status::Transport)?;
            return Err(Status::ServiceSpecific { code: sc, message });
        }
        Err(Status::Exception { code, message })
    }
}

impl From<StatusT> for Status {
    fn from(s: StatusT) -> Self {
        Status::Transport(s)
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Status::Transport(s) => write!(f, "transport error {} ({})", s, status_name(*s)),
            Status::Exception { code, message } => write!(f, "exception {code}: {message}"),
            Status::ServiceSpecific { code, message } => {
                write!(f, "service specific error {code}: {message}")
            }
        }
    }
}

impl std::error::Error for Status {}
