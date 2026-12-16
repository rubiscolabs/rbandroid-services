//! Extension points for `IActivityManager` methods that live in another crate (`rbpi`: the PendingIntent methods and the
//! URI-permission methods). A [`CodeHandler`] announces the transaction codes it answers; the `activity` binder routes
//! them to it **before** its own hand-written and generated tables, so a handler also overrides the neutral answers
//! `rbsvc-am` gives to `getInfoForIntentSender` / `queryIntentComponentsForIntentSender` / `checkUriPermission*` / ...
//!
//! Nothing here is used unless a handler is installed (`ActivityManager::add_handler`).

use rbbinder::{Parcel, StatusT};

/// An object that answers some `android.app.IActivityManager` transactions itself.
pub trait CodeHandler: Send + Sync {
    /// The `IActivityManager` transaction codes (`FIRST_CALL_TRANSACTION + n`) this handler answers.
    fn codes(&self) -> &[u32];

    /// Answers one request. The interface token has been checked and consumed; `data` is positioned at the first
    /// argument. Write the reply (`writeNoException` + results, or an exception header) as the generated stub would.
    /// The caller is `rbbinder::calling_pid()` / `calling_uid()`.
    fn transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT;

    /// `forceStopPackage` / `killApplication` finished for `package` in `user_id`
    /// (`ActivityManagerService.finishForceStopPackageLocked`: PendingIntents are canceled, transient URI grants removed).
    fn package_force_stopped(&self, _package: &str, _user_id: i32) {}
}
