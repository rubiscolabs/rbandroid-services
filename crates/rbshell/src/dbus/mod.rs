//! A hand-written D-Bus client (no crates.io dependency): wire marshalling, messages, and a persistent
//! connection with one I/O thread. See `docs/core/rbshell.md` ("Why hand-written") for the decision.

pub mod conn;
pub mod marshal;
pub mod message;

pub use conn::{
    parse_address, Bus, BusConfig, DbusError, MatchRule, MethodError, MethodResult, ObjectHandler, PendingReply, Transport, WeakBus, BUS_IFACE, BUS_NAME,
    BUS_PATH, NAME_FLAG_ALLOW_REPLACEMENT, NAME_FLAG_DO_NOT_QUEUE, NAME_FLAG_REPLACE_EXISTING, REQUEST_NAME_ALREADY_OWNER, REQUEST_NAME_PRIMARY_OWNER,
};
pub use marshal::{signature_of, MarshalError, Type, Value};
pub use message::Message;
