//! # rbnotify
//!
//! The functional core of Android's `NotificationManagerService` for Rubisco: records and the enqueue
//! pipeline, channels and groups (`PreferencesHelper`), ranking, auto-grouping (`GroupHelper`), snooze,
//! toasts, Do Not Disturb filtering, listeners (the Rubisco shell is the privileged one) and the
//! persistence format. No binder, no threads, no clock of its own, no filesystem: everything outside
//! goes through [`Host`] (queries and effects) and [`Store`] (persistence). See `docs/core/rbnotify.md`.
//!
//! Entry point: [`NotificationService`]. Every public method of it corresponds to one
//! `INotificationManager` / `INotificationListener` binder call or system callback and is documented
//! with the Android method it mirrors.

#![allow(clippy::too_many_arguments, clippy::collapsible_if, clippy::collapsible_else_if, clippy::if_same_then_else)]

pub mod cancel;
pub mod channel;
pub mod channels_api;
pub mod consts;
pub mod enqueue;
pub mod error;
pub mod group;
pub mod host;
pub mod listeners;
pub mod misc_api;
pub mod polite;
pub mod prefs;
pub mod ranking;
pub mod record;
pub mod service;
pub mod snooze;
pub mod textfmt;
pub mod toast;
pub mod types;
pub mod usage;
pub mod zen;

pub use channel::{NotificationChannel, NotificationChannelGroup};
pub use error::{ExceptionKind, NResult, NotifyError};
pub use host::{
    Alert, Broadcast, CallbackRef, Caller, Effect, FgsPolicy, Host, IntentKind, ListenerEvent, ListenerId, MemoryStore,
    PackageInfo, PermissionState, Store, ToastContent, ToastHide, ToastShow, ToastToken,
};
pub use ranking::{Ranking, RankingMode, RankingUpdate};
pub use service::{Config, DropReason, EnqueueOutcome, NotificationService, Removal};
pub use toast::ToastInfo;
pub use types::*;
pub use zen::{AutomaticZenRule, Policy};

#[cfg(test)]
mod tests;
