//! Builders for the system broadcasts `system_server` emits itself, with the flags, extras,
//! permissions and options Android 16 gives them (so the adapter does not have to know them).
//! Each returns a [`BroadcastArgs`] sent as `SYSTEM_UID`; hand it to
//! [`crate::Broadcaster::broadcast_intent`].
//!
//! Sources: `UserController.java` (`sendLockedBootCompletedBroadcast`, `finishUserUnlocked...`,
//! `broadcastBootCompletedIntent`, `sendUserStarted...`), `pm/BroadcastHelper.java`
//! (`doSendBroadcast`, `sendPackageAddedForNewUsers`, `sendPackageRemovedBroadcasts`,
//! `sendPackageChangedBroadcast`).

use crate::consts::{actions, extras, flags::*, perm, user::*};
use crate::intent::{Intent, Uri, Value};
use crate::types::*;

/// pid used for broadcasts the core is told come from system_server itself.
pub const SYSTEM_PID: i32 = 0;

fn system(intent: Intent, user: i32) -> BroadcastArgs {
    let mut a = BroadcastArgs::new(intent, SYSTEM_UID, SYSTEM_PID);
    a.user_id = user;
    a.caller_package = Some("android".to_string());
    a
}

fn temp_allowlist(reason: i32) -> BroadcastOptions {
    // getTemporaryAppAllowlistBroadcastOptions: 10 s
    BroadcastOptions {
        temporary_app_allowlist_duration_ms: 10_000,
        temporary_app_allowlist_reason: reason,
        ..Default::default()
    }
}

/// `ACTION_LOCKED_BOOT_COMPLETED` for `user`: not abortable, offloaded, reaches stopped-state
/// background receivers, requires `RECEIVE_BOOT_COMPLETED`; `result_to` (system receiver) is told
/// when it is done. Receivers that are not direct-boot aware are filtered out while the user is
/// still locked.
pub fn locked_boot_completed(user: i32, result_to: Option<u64>) -> BroadcastArgs {
    let i = Intent::new(actions::LOCKED_BOOT_COMPLETED)
        .with_extra(extras::EXTRA_USER_HANDLE, Value::Int(user))
        .with_flags(FLAG_RECEIVER_NO_ABORT | FLAG_RECEIVER_OFFLOAD | FLAG_RECEIVER_INCLUDE_BACKGROUND);
    let mut a = system(i, user).require(perm::RECEIVE_BOOT_COMPLETED).options(temp_allowlist(0));
    if let Some(r) = result_to {
        a = a.result_to(r, None);
    }
    a
}

/// `ACTION_BOOT_COMPLETED` for `user` (sent once the user is unlocked).
pub fn boot_completed(user: i32, result_to: Option<u64>) -> BroadcastArgs {
    let i = Intent::new(actions::BOOT_COMPLETED)
        .with_extra(extras::EXTRA_USER_HANDLE, Value::Int(user))
        .with_flags(FLAG_RECEIVER_NO_ABORT | FLAG_RECEIVER_INCLUDE_BACKGROUND | FLAG_RECEIVER_OFFLOAD);
    let mut a = system(i, user).require(perm::RECEIVE_BOOT_COMPLETED).options(temp_allowlist(0));
    if let Some(r) = result_to {
        a = a.result_to(r, None);
    }
    a
}

fn user_event(action: &str, user: i32, flags: u32) -> BroadcastArgs {
    let i = Intent::new(action)
        .with_extra(extras::EXTRA_USER_HANDLE, Value::Int(user))
        .with_flags(flags);
    system(i, USER_ALL)
}

/// `ACTION_USER_STARTED`: registered receivers only, foreground.
pub fn user_started(user: i32) -> BroadcastArgs {
    user_event(actions::USER_STARTED, user, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND)
}
/// `ACTION_USER_UNLOCKED`: registered receivers only, foreground.
pub fn user_unlocked(user: i32) -> BroadcastArgs {
    user_event(actions::USER_UNLOCKED, user, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND)
}
/// `ACTION_USER_STOPPED`.
pub fn user_stopped(user: i32) -> BroadcastArgs {
    user_event(actions::USER_STOPPED, user, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND)
}
/// `ACTION_USER_FOREGROUND`.
pub fn user_foreground(user: i32) -> BroadcastArgs {
    user_event(actions::USER_FOREGROUND, user, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND)
}
/// `ACTION_USER_BACKGROUND`.
pub fn user_background(user: i32) -> BroadcastArgs {
    user_event(actions::USER_BACKGROUND, user, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND)
}
/// `ACTION_USER_SWITCHED`: requires `MANAGE_USERS`.
pub fn user_switched(new_user: i32) -> BroadcastArgs {
    user_event(actions::USER_SWITCHED, new_user, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND)
        .require(perm::MANAGE_USERS)
}
/// `ACTION_USER_STARTING`: ordered, registered receivers only, with a final result receiver.
pub fn user_starting(user: i32, result_to: u64) -> BroadcastArgs {
    user_event(actions::USER_STARTING, user, FLAG_RECEIVER_REGISTERED_ONLY)
        .ordered()
        .result_to(result_to, None)
}
/// `ACTION_USER_STOPPING`: ordered, registered receivers only.
pub fn user_stopping(user: i32, result_to: u64) -> BroadcastArgs {
    let mut a = user_event(actions::USER_STOPPING, user, FLAG_RECEIVER_REGISTERED_ONLY)
        .ordered()
        .result_to(result_to, None);
    a.intent.extras.insert("android.intent.extra.SHUTDOWN_USERSPACE_ONLY".into(), Value::Bool(true));
    a
}
/// `ACTION_USER_ADDED` (sent by `UserManagerService`; requires MANAGE_USERS).
pub fn user_added(user: i32) -> BroadcastArgs {
    let mut a = user_event(actions::USER_ADDED, user, FLAG_RECEIVER_INCLUDE_BACKGROUND);
    a.required_permissions.push(perm::MANAGE_USERS.into());
    a
}
/// `ACTION_USER_REMOVED`.
pub fn user_removed(user: i32) -> BroadcastArgs {
    let mut a = user_event(actions::USER_REMOVED, user, FLAG_RECEIVER_INCLUDE_BACKGROUND);
    a.required_permissions.push(perm::MANAGE_USERS.into());
    a
}
/// `ACTION_SHUTDOWN` (delivered even to a stopped user).
pub fn shutdown() -> BroadcastArgs {
    system(Intent::new(actions::SHUTDOWN).with_flags(FLAG_RECEIVER_FOREGROUND), USER_ALL)
}

fn package_intent(action: &str, pkg: Option<&str>, user: i32, flags: u32) -> Intent {
    let mut i = Intent::new(action);
    if let Some(p) = pkg {
        i.data = Some(Uri::parse(&format!("package:{}", p)));
    }
    i.extras.insert(extras::EXTRA_USER_HANDLE.into(), Value::Int(user));
    i.flags |= FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT | flags;
    i
}

/// `ACTION_PACKAGE_ADDED` (`extras`: `EXTRA_UID`, `EXTRA_REPLACING` when updating). Package
/// broadcasts from `BroadcastHelper.doSendBroadcast` carry `EXTRA_USER_HANDLE`.
pub fn package_added(package: &str, uid: i32, replacing: bool, user: i32) -> BroadcastArgs {
    let mut i = package_intent(actions::PACKAGE_ADDED, Some(package), user, 0);
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid_for(user, uid)));
    if replacing {
        i.extras.insert(extras::EXTRA_REPLACING.into(), Value::Bool(true));
    }
    system(i, user)
}

/// `ACTION_PACKAGE_REMOVED`. For an update-removal pass `replacing=true`; `dont_kill_app` mirrors
/// `EXTRA_DONT_KILL_APP`; `data_removed` is `EXTRA_DATA_REMOVED`.
pub fn package_removed(
    package: &str,
    uid: i32,
    data_removed: bool,
    replacing: bool,
    dont_kill_app: bool,
    removed_for_all_users: bool,
    user: i32,
) -> BroadcastArgs {
    let mut i = package_intent(actions::PACKAGE_REMOVED, Some(package), user, 0);
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid_for(user, uid)));
    i.extras.insert(extras::EXTRA_DATA_REMOVED.into(), Value::Bool(data_removed));
    i.extras.insert(extras::EXTRA_DONT_KILL_APP.into(), Value::Bool(dont_kill_app));
    i.extras.insert(extras::EXTRA_USER_INITIATED.into(), Value::Bool(true));
    i.extras.insert(extras::EXTRA_REMOVED_FOR_ALL_USERS.into(), Value::Bool(removed_for_all_users));
    if replacing {
        i.extras.insert(extras::EXTRA_REPLACING.into(), Value::Bool(true));
    }
    system(i, user)
}

/// `ACTION_PACKAGE_REPLACED` (an updated package; `EXTRA_UID`, `EXTRA_REPLACING`).
pub fn package_replaced(package: &str, uid: i32, user: i32) -> BroadcastArgs {
    let mut i = package_intent(actions::PACKAGE_REPLACED, Some(package), user, 0);
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid_for(user, uid)));
    i.extras.insert(extras::EXTRA_REPLACING.into(), Value::Bool(true));
    system(i, user)
}

/// `ACTION_MY_PACKAGE_REPLACED`: explicit to the updated package (so manifest receivers get it
/// despite the background limits), with a temporary allowlist.
pub fn my_package_replaced(package: &str, user: i32) -> BroadcastArgs {
    let mut i = package_intent(actions::MY_PACKAGE_REPLACED, None, user, FLAG_RECEIVER_INCLUDE_BACKGROUND);
    i.package = Some(package.to_string());
    system(i, user).options(temp_allowlist(0))
}

/// `ACTION_PACKAGE_CHANGED`; `components` is `EXTRA_CHANGED_COMPONENT_NAME_LIST` (the package name
/// itself means the whole package changed; otherwise only registered receivers are told).
pub fn package_changed(package: &str, uid: i32, components: &[&str], dont_kill_app: bool, user: i32) -> BroadcastArgs {
    let whole_package = components.iter().any(|c| *c == package);
    let flags = if whole_package { 0 } else { FLAG_RECEIVER_REGISTERED_ONLY };
    let mut i = package_intent(actions::PACKAGE_CHANGED, Some(package), user, flags);
    i.extras.insert(
        extras::EXTRA_CHANGED_COMPONENT_NAME_LIST.into(),
        Value::StrArray(components.iter().map(|s| s.to_string()).collect()),
    );
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid_for(user, uid)));
    if dont_kill_app {
        i.extras.insert(extras::EXTRA_DONT_KILL_APP.into(), Value::Bool(true));
    }
    system(i, user)
}

/// `ACTION_PACKAGE_DATA_CLEARED`.
pub fn package_data_cleared(package: &str, uid: i32, user: i32) -> BroadcastArgs {
    let mut i = package_intent(actions::PACKAGE_DATA_CLEARED, Some(package), user, 0);
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid_for(user, uid)));
    system(i, user)
}

/// `ACTION_PACKAGE_RESTARTED` (force-stop): registered receivers only in practice.
pub fn package_restarted(package: &str, uid: i32, user: i32) -> BroadcastArgs {
    let mut i = package_intent(actions::PACKAGE_RESTARTED, Some(package), user, FLAG_RECEIVER_FOREGROUND);
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid_for(user, uid)));
    system(i, user)
}

/// `ACTION_UID_REMOVED` (`EXTRA_UID`).
pub fn uid_removed(uid: i32, user: i32) -> BroadcastArgs {
    let mut i = Intent::new(actions::UID_REMOVED);
    i.extras.insert(extras::EXTRA_UID.into(), Value::Int(uid));
    i.flags |= FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT | FLAG_RECEIVER_INCLUDE_BACKGROUND;
    system(i, user)
}
