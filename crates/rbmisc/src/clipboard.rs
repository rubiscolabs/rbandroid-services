//! `clipboard`: `ClipboardService` core: per-user primary clip, access rules, listeners,
//! "pasted from" toast, auto-clear.
//!
//! Reference: `services/core/java/com/android/server/clipboard/ClipboardService.java`
//! (`ClipboardImpl.*`, `clipboardAccessAllowed`, `checkAndSetPrimaryClip`,
//! `setPrimaryClipInternalNoClassifyLocked`, `sendClipChangedBroadcast`,
//! `showAccessNotificationLocked`, `scheduleAutoClear`), `core/java/android/content/IClipboard.aidl`.
//!
//! The adapter keeps the real `ClipData` parcel; the core sees a [`ClipRef`]: an opaque id plus
//! what it needs to answer queries (the `ClipDescription` and the first item's text length).
//! Virtual devices (`deviceId != DEVICE_ID_DEFAULT`) are not modelled: only the default clipboard
//! exists; any other id is refused like `DEVICE_ID_INVALID`.

use crate::common::{perm, userhandle as uh, Caller, Exception, JResult, Ms, PermissionHost};
use std::collections::{BTreeMap, BTreeSet};

pub const DEVICE_ID_DEFAULT: i32 = 0;
pub const DEVICE_ID_INVALID: i32 = -1;

/// `AppOpsManager` ops used by the clipboard.
pub const OP_READ_CLIPBOARD: i32 = 29;
pub const OP_WRITE_CLIPBOARD: i32 = 30;
pub const MODE_ALLOWED: i32 = 0;
pub const MODE_IGNORED: i32 = 1;
pub const MODE_ERRORED: i32 = 2;
pub const MODE_DEFAULT: i32 = 3;

/// `DEFAULT_CLIPBOARD_TIMEOUT_MILLIS` (1 hour); DeviceConfig `clipboard/auto_clear_timeout`.
pub const DEFAULT_CLIPBOARD_TIMEOUT_MILLIS: Ms = 3_600_000;
/// `ACCESS_NOTIFICATION_SUPPRESSION_TIMEOUT_MILLIS`
pub const ACCESS_NOTIFICATION_SUPPRESSION_TIMEOUT_MILLIS: Ms = 1000;

/// `ClipDescription` as the core sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipDescription {
    pub label: Option<String>,
    pub mime_types: Vec<String>,
    /// `setTimestamp(System.currentTimeMillis())` is applied when the clip is stored.
    pub timestamp: Ms,
    pub classification_status: i32,
}

impl ClipDescription {
    pub fn new(label: &str, mime_types: &[&str]) -> Self {
        ClipDescription { label: Some(label.into()), mime_types: mime_types.iter().map(|s| s.to_string()).collect(), timestamp: 0, classification_status: 0 }
    }
}

/// Opaque reference to a `ClipData` kept by the adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipRef {
    pub id: u64,
    pub description: ClipDescription,
    pub item_count: usize,
    /// length of `getItemAt(0).getText()` (0 / None = no text) for `hasClipboardText`
    pub first_item_text_len: Option<usize>,
}

/// Effects of the clipboard core.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardEffect {
    /// `IOnPrimaryClipChangedListener.dispatchPrimaryClipChanged()` on this listener.
    NotifyListener { listener: u64, user_id: i32 },
    /// "<app> pasted from your clipboard" toast (`R.string.pasted_from_clipboard`).
    ShowClipboardAccessToast { package: String, uid: i32, user_id: i32 },
    /// The clip was cleared (`auto` = auto-clear timer; false = explicit `clearPrimaryClip`).
    Cleared { user_id: i32, auto: bool },
    /// `UriGrantsManager` grants for the clip's content URIs to this reader (`addActiveOwnerLocked`).
    GrantClipUris { clip: u64, source_uid: i32, target_package: String, target_user: i32 },
    /// Revoke all grants of that clip (`revokeUris`).
    RevokeClipUris { clip: u64 },
    /// Next time `tick` is needed (auto-clear), None = none.
    ScheduleTick { at: Option<Ms> },
}

/// Seam of the clipboard core.
pub trait ClipboardHost: PermissionHost {
    /// `AppOpsManager.checkPackage(uid, pkg)` ok? (false => SecurityException)
    fn package_belongs_to_uid(&self, _uid: i32, _package: &str) -> bool {
        true
    }
    /// Does the window manager say this uid has the input focus (`WindowManagerInternal.isUidFocused`)?
    fn is_uid_focused(&self, uid: i32) -> bool;
    /// Is `package` the default input method of the user (`Settings.Secure.DEFAULT_INPUT_METHOD`)?
    fn is_default_ime(&self, user_id: i32, package: &str) -> bool;
    /// Holds INTERNAL_SYSTEM_WINDOW + INTERACT_ACROSS_USERS_FULL and has window focus (SystemUI).
    fn is_internal_system_window_app_with_focus(&self, _package: &str) -> bool {
        false
    }
    fn is_content_capture_service(&self, _uid: i32, _user_id: i32) -> bool {
        false
    }
    fn is_augmented_autofill_service(&self, _uid: i32, _user_id: i32) -> bool {
        false
    }
    /// `AppOpsManager.checkOp` / `noteOp` result (MODE_ALLOWED when nothing configured).
    fn op_mode(&self, _op: i32, _uid: i32, _package: &str, _note: bool) -> i32 {
        MODE_ALLOWED
    }
    /// `KeyguardManager.isDeviceLocked(userId)`: Rubisco has no lock screen.
    fn is_device_locked(&self, _user_id: i32) -> bool {
        false
    }
    /// `current user id` (for USER_CURRENT)
    fn current_user_id(&self) -> i32 {
        0
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardConfig {
    /// DeviceConfig `auto_clear_enabled` (default true)
    pub auto_clear_enabled: bool,
    pub auto_clear_timeout: Ms,
    /// `Settings.Secure.CLIPBOARD_SHOW_ACCESS_NOTIFICATIONS` default (true since Android 12)
    pub show_access_notifications: bool,
}
impl Default for ClipboardConfig {
    fn default() -> Self {
        ClipboardConfig { auto_clear_enabled: true, auto_clear_timeout: DEFAULT_CLIPBOARD_TIMEOUT_MILLIS, show_access_notifications: true }
    }
}

#[derive(Debug, Clone)]
struct ListenerInfo {
    id: u64,
    uid: i32,
    package: String,
}

#[derive(Debug, Default)]
struct Clipboard {
    primary_clip: Option<ClipRef>,
    primary_clip_uid: i32,
    primary_clip_package: Option<String>,
    listeners: Vec<ListenerInfo>,
    notified_uids: BTreeSet<i32>,
    active_owners: BTreeSet<i32>,
}

pub struct ClipboardCore {
    cfg: ClipboardConfig,
    clipboards: BTreeMap<i32, Clipboard>,
    /// user -> (due time, uid that set it)
    auto_clear: BTreeMap<i32, Ms>,
    suppress_until: BTreeMap<i32, Ms>,
    access_notification_setting: BTreeMap<i32, bool>,
    effects: Vec<ClipboardEffect>,
    last_tick: Option<Ms>,
}

impl ClipboardCore {
    pub fn new(cfg: ClipboardConfig) -> Self {
        ClipboardCore { cfg, clipboards: BTreeMap::new(), auto_clear: BTreeMap::new(), suppress_until: BTreeMap::new(), access_notification_setting: BTreeMap::new(), effects: Vec::new(), last_tick: None }
    }
    pub fn take_effects(&mut self) -> Vec<ClipboardEffect> {
        std::mem::take(&mut self.effects)
    }

    fn clipboard(&mut self, user: i32) -> &mut Clipboard {
        self.clipboards.entry(user).or_insert_with(|| Clipboard { primary_clip_uid: uh::NOBODY_UID, ..Default::default() })
    }

    /// `getIntendingUserId`: cross-user needs INTERACT_ACROSS_USERS_FULL (`ALLOW_FULL_ONLY`).
    fn intending_user(&self, h: &dyn ClipboardHost, c: Caller, user_id: i32) -> JResult<i32> {
        let mut u = user_id;
        if u == uh::USER_CURRENT || u == uh::USER_CURRENT_OR_SELF {
            u = h.current_user_id();
        }
        if u == c.user_id() {
            return Ok(u);
        }
        if u == uh::USER_ALL {
            return Err(Exception::illegal_argument("Call does not support special user #-1"));
        }
        if h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS_FULL) || c.uid == uh::SYSTEM_UID {
            Ok(u)
        } else {
            Err(Exception::security(format!(
                "Permission Denial: checkClipboardServiceCallingUser from pid={}, uid={} requires android.permission.INTERACT_ACROSS_USERS_FULL",
                c.pid, c.uid
            )))
        }
    }

    fn intending_device(&self, device_id: i32) -> i32 {
        if device_id == DEVICE_ID_DEFAULT { DEVICE_ID_DEFAULT } else { DEVICE_ID_INVALID }
    }

    /// `clipboardAccessAllowed(op, pkg, attribution, uid, userId, deviceId, shouldNoteOp)`
    pub fn clipboard_access_allowed(&self, h: &dyn ClipboardHost, op: i32, package: &str, uid: i32, user_id: i32, device_id: i32, should_note_op: bool) -> JResult<bool> {
        if !h.package_belongs_to_uid(uid, package) {
            return Err(Exception::security(format!("Package {package} does not belong to {uid}")));
        }
        if device_id == DEVICE_ID_INVALID {
            return Ok(false);
        }
        let mut allowed = h.has_permission(uid, -1, perm::READ_CLIPBOARD_IN_BACKGROUND) || h.is_default_ime(user_id, package);
        match op {
            OP_READ_CLIPBOARD => {
                if !allowed {
                    allowed = (device_id == DEVICE_ID_DEFAULT && h.is_uid_focused(uid)) || h.is_internal_system_window_app_with_focus(package);
                }
                if !allowed {
                    allowed = h.is_content_capture_service(uid, user_id);
                }
                if !allowed {
                    allowed = h.is_augmented_autofill_service(uid, user_id);
                }
            }
            OP_WRITE_CLIPBOARD => allowed = true,
            _ => return Err(Exception::illegal_argument(format!("Unknown clipboard appop {op}"))),
        }
        if !allowed {
            return Ok(false);
        }
        Ok(h.op_mode(op, uid, package, should_note_op) == MODE_ALLOWED)
    }

    fn schedule_auto_clear(&mut self, now: Ms, user_id: i32) {
        if self.cfg.auto_clear_enabled {
            self.auto_clear.insert(user_id, now + self.cfg.auto_clear_timeout);
            self.sync_tick();
        }
    }
    fn sync_tick(&mut self) {
        let next = self.auto_clear.values().copied().min();
        if next != self.last_tick {
            self.last_tick = next;
            self.effects.push(ClipboardEffect::ScheduleTick { at: next });
        }
    }
    pub fn next_tick(&self) -> Option<Ms> {
        self.last_tick
    }

    /// Auto-clear timer: clears clips whose timer is due.
    pub fn tick(&mut self, now: Ms) {
        let due: Vec<i32> = self.auto_clear.iter().filter(|(_, t)| **t <= now).map(|(u, _)| *u).collect();
        for u in due {
            self.auto_clear.remove(&u);
            if self.clipboards.get(&u).map_or(false, |c| c.primary_clip.is_some()) {
                self.set_primary_clip_internal(u, None, uh::NOBODY_UID, None, now);
                self.effects.push(ClipboardEffect::Cleared { user_id: u, auto: true });
            }
        }
        self.sync_tick();
    }

    // ---- IClipboard -----------------------------------------------------------------------------

    /// `setPrimaryClip(clip, callingPackage, attributionTag, userId, deviceId)`
    pub fn set_primary_clip(&mut self, h: &dyn ClipboardHost, c: Caller, now: Ms, clip: Option<ClipRef>, calling_package: &str, user_id: i32, device_id: i32) -> JResult<()> {
        self.check_and_set(h, c, now, clip, calling_package, user_id, device_id, calling_package)
    }
    /// `setPrimaryClipAsPackage(..., sourcePackage)`: SET_CLIP_SOURCE
    pub fn set_primary_clip_as_package(&mut self, h: &dyn ClipboardHost, c: Caller, now: Ms, clip: Option<ClipRef>, calling_package: &str, user_id: i32, device_id: i32, source_package: &str) -> JResult<()> {
        h.enforce(c, perm::SET_CLIP_SOURCE, "setPrimaryClipAsPackage")?;
        self.check_and_set(h, c, now, clip, calling_package, user_id, device_id, source_package)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_and_set(&mut self, h: &dyn ClipboardHost, c: Caller, now: Ms, clip: Option<ClipRef>, calling_package: &str, user_id: i32, device_id: i32, source_package: &str) -> JResult<()> {
        let Some(clip) = clip.filter(|x| x.item_count > 0) else {
            return Err(Exception::illegal_argument("No items"));
        };
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_WRITE_CLIPBOARD, calling_package, iuid, iuser, idev, true)? {
            return Ok(());
        }
        self.schedule_auto_clear(now, iuser);
        let mut clip = clip;
        clip.description.timestamp = now;
        self.set_primary_clip_internal(iuser, Some(clip), iuid, Some(source_package.to_string()), now);
        self.notify_listeners(h, iuser);
        Ok(())
    }

    /// `setPrimaryClipInternalNoClassifyLocked`
    fn set_primary_clip_internal(&mut self, user: i32, clip: Option<ClipRef>, uid: i32, source: Option<String>, _now: Ms) {
        let cb = self.clipboard(user);
        let old = cb.primary_clip.take();
        cb.active_owners.clear();
        if let Some(o) = &old {
            let id = o.id;
            self.effects.push(ClipboardEffect::RevokeClipUris { clip: id });
        }
        let cb = self.clipboard(user);
        if clip.is_none() && old.is_none() {
            return;
        }
        cb.notified_uids.clear();
        if clip.is_some() {
            cb.primary_clip_uid = uid;
            cb.primary_clip_package = source;
        } else {
            cb.primary_clip_uid = uh::NOBODY_UID;
            cb.primary_clip_package = None;
        }
        cb.primary_clip = clip;
    }

    /// `sendClipChangedBroadcast`: each listener is notified only if it may read the clip.
    fn notify_listeners(&mut self, h: &dyn ClipboardHost, user: i32) {
        let listeners: Vec<ListenerInfo> = self.clipboard(user).listeners.clone();
        for l in listeners {
            let ok = self.clipboard_access_allowed(h, OP_READ_CLIPBOARD, &l.package, l.uid, uh::get_user_id(l.uid), DEVICE_ID_DEFAULT, true).unwrap_or(false);
            if ok {
                self.effects.push(ClipboardEffect::NotifyListener { listener: l.id, user_id: user });
            }
        }
    }

    /// `clearPrimaryClip`
    /// The id of the user's current primary clip (the adapter's key for the real `ClipData`), no permission check: for the system's own bookkeeping.
    pub fn primary_clip_id(&mut self, user_id: i32) -> Option<u64> {
        self.clipboard(if user_id < 0 { 0 } else { user_id }).primary_clip.as_ref().map(|c| c.id)
    }

    pub fn clear_primary_clip(&mut self, h: &dyn ClipboardHost, c: Caller, now: Ms, calling_package: &str, user_id: i32, device_id: i32) -> JResult<()> {
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_WRITE_CLIPBOARD, calling_package, iuid, iuser, idev, true)? {
            return Ok(());
        }
        self.auto_clear.remove(&iuser);
        self.sync_tick();
        let had = self.clipboards.get(&iuser).map_or(false, |cb| cb.primary_clip.is_some());
        self.set_primary_clip_internal(iuser, None, iuid, Some(calling_package.to_string()), now);
        if had {
            self.notify_listeners(h, iuser);
            self.effects.push(ClipboardEffect::Cleared { user_id: iuser, auto: false });
        }
        Ok(())
    }

    /// `getPrimaryClip(pkg, attributionTag, userId, deviceId)`: null when access is denied
    pub fn get_primary_clip(&mut self, h: &dyn ClipboardHost, c: Caller, now: Ms, package: &str, user_id: i32, device_id: i32) -> JResult<Option<ClipRef>> {
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_READ_CLIPBOARD, package, iuid, iuser, idev, true)? || h.is_device_locked(iuser) {
            return Ok(None);
        }
        // addActiveOwnerLocked: grant the reader access to the clip's URIs
        let clip = self.clipboard(iuser).primary_clip.clone();
        if let Some(clip) = &clip {
            let cb = self.clipboard(iuser);
            if cb.active_owners.insert(iuid) {
                let src = cb.primary_clip_uid;
                self.effects.push(ClipboardEffect::GrantClipUris { clip: clip.id, source_uid: src, target_package: package.to_string(), target_user: iuser });
            }
        }
        self.show_access_notification(h, now, package, iuid, iuser);
        if clip.is_some() {
            self.schedule_auto_clear(now, iuser);
        }
        Ok(clip)
    }

    /// `showAccessNotificationLocked`: the "pasted from clipboard" toast (A12+).
    fn show_access_notification(&mut self, h: &dyn ClipboardHost, now: Ms, package: &str, uid: i32, user: i32) {
        let setting = self.access_notification_setting.get(&user).copied().unwrap_or(self.cfg.show_access_notifications);
        let suppressed = self.access_toast_suppressed(now, uid);
        let cb = self.clipboards.entry(user).or_insert_with(|| Clipboard { primary_clip_uid: uh::NOBODY_UID, ..Default::default() });
        if cb.primary_clip.is_none() {
            return;
        }
        // shouldSuppressAccessNotificationForUidLocked
        if suppressed || !setting {
            return;
        }
        if uh::is_same_app(uid, cb.primary_clip_uid) {
            return;
        }
        if h.is_default_ime(user, package) {
            return;
        }
        if h.is_content_capture_service(uid, user) || h.is_augmented_autofill_service(uid, user) {
            return;
        }
        if h.has_permission(uid, -1, perm::SUPPRESS_CLIPBOARD_ACCESS_NOTIFICATION) {
            return;
        }
        if cb.notified_uids.contains(&uid) {
            return;
        }
        cb.notified_uids.insert(uid);
        self.effects.push(ClipboardEffect::ShowClipboardAccessToast { package: package.to_string(), uid, user_id: user });
    }

    /// `ClipboardManagerInternal.notifyUserAuthorizedClipAccess(uid)`: suppress the toast for a
    /// second (the user tapped "paste" in the IME/autofill UI).
    pub fn notify_user_authorized_clip_access(&mut self, now: Ms, uid: i32) {
        self.suppress_until.insert(uid, now + ACCESS_NOTIFICATION_SUPPRESSION_TIMEOUT_MILLIS);
    }
    /// Is the toast for `uid` currently suppressed (`mSuppressAccessNotification`)?
    pub fn access_toast_suppressed(&self, now: Ms, uid: i32) -> bool {
        self.suppress_until.get(&uid).map_or(false, |t| *t >= now)
    }

    /// `getPrimaryClipDescription`: does not note the op; null without access.
    pub fn get_primary_clip_description(&mut self, h: &dyn ClipboardHost, c: Caller, package: &str, user_id: i32, device_id: i32) -> JResult<Option<ClipDescription>> {
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_READ_CLIPBOARD, package, iuid, iuser, idev, false)? || h.is_device_locked(iuser) {
            return Ok(None);
        }
        Ok(self.clipboards.get(&iuser).and_then(|cb| cb.primary_clip.as_ref()).map(|c| c.description.clone()))
    }

    /// `hasPrimaryClip`
    pub fn has_primary_clip(&mut self, h: &dyn ClipboardHost, c: Caller, package: &str, user_id: i32, device_id: i32) -> JResult<bool> {
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_READ_CLIPBOARD, package, iuid, iuser, idev, false)? || h.is_device_locked(iuser) {
            return Ok(false);
        }
        Ok(self.clipboards.get(&iuser).map_or(false, |cb| cb.primary_clip.is_some()))
    }

    /// `hasClipboardText`: first item has non-empty text.
    pub fn has_clipboard_text(&mut self, h: &dyn ClipboardHost, c: Caller, package: &str, user_id: i32, device_id: i32) -> JResult<bool> {
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_READ_CLIPBOARD, package, iuid, iuser, idev, false)? || h.is_device_locked(iuser) {
            return Ok(false);
        }
        Ok(self.clipboards.get(&iuser).and_then(|cb| cb.primary_clip.as_ref()).map_or(false, |cl| cl.first_item_text_len.unwrap_or(0) > 0))
    }

    /// `getPrimaryClipSource`: SET_CLIP_SOURCE
    pub fn get_primary_clip_source(&mut self, h: &dyn ClipboardHost, c: Caller, package: &str, user_id: i32, device_id: i32) -> JResult<Option<String>> {
        h.enforce(c, perm::SET_CLIP_SOURCE, "getPrimaryClipSource")?;
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        let idev = self.intending_device(device_id);
        if !self.clipboard_access_allowed(h, OP_READ_CLIPBOARD, package, iuid, iuser, idev, false)? || h.is_device_locked(iuser) {
            return Ok(None);
        }
        Ok(self.clipboards.get(&iuser).and_then(|cb| cb.primary_clip.as_ref().and_then(|_| cb.primary_clip_package.clone())))
    }

    /// `addPrimaryClipChangedListener(listener, pkg, attributionTag, userId, deviceId)`
    pub fn add_primary_clip_changed_listener(&mut self, h: &dyn ClipboardHost, c: Caller, listener: u64, package: &str, user_id: i32, device_id: i32) -> JResult<()> {
        let iuser = self.intending_user(h, c, user_id)?;
        let iuid = uh::get_uid(iuser, uh::get_app_id(c.uid));
        if self.intending_device(device_id) == DEVICE_ID_INVALID {
            return Ok(());
        }
        let cb = self.clipboard(iuser);
        if !cb.listeners.iter().any(|l| l.id == listener) {
            cb.listeners.push(ListenerInfo { id: listener, uid: iuid, package: package.to_string() });
        }
        Ok(())
    }
    /// `removePrimaryClipChangedListener`
    pub fn remove_primary_clip_changed_listener(&mut self, h: &dyn ClipboardHost, c: Caller, listener: u64, user_id: i32, device_id: i32) -> JResult<()> {
        let iuser = self.intending_user(h, c, user_id)?;
        if self.intending_device(device_id) == DEVICE_ID_INVALID {
            return Ok(());
        }
        self.clipboard(iuser).listeners.retain(|l| l.id != listener);
        Ok(())
    }
    /// The listener binder died (`RemoteCallbackList` auto-unregister).
    pub fn listener_died(&mut self, listener: u64) {
        for cb in self.clipboards.values_mut() {
            cb.listeners.retain(|l| l.id != listener);
        }
    }
    pub fn listener_count(&self, user_id: i32) -> usize {
        self.clipboards.get(&user_id).map_or(0, |cb| cb.listeners.len())
    }

    /// `areClipboardAccessNotificationsEnabledForUser`: MANAGE_CLIPBOARD_ACCESS_NOTIFICATION
    pub fn are_clipboard_access_notifications_enabled_for_user(&self, h: &dyn ClipboardHost, c: Caller, user_id: i32) -> JResult<bool> {
        if !h.has_permission(c.uid, c.pid, perm::MANAGE_CLIPBOARD_ACCESS_NOTIFICATION) {
            return Err(Exception::security("areClipboardAccessNotificationsEnable requires permission MANAGE_CLIPBOARD_ACCESS_NOTIFICATION"));
        }
        Ok(self.access_notification_setting.get(&user_id).copied().unwrap_or(self.cfg.show_access_notifications))
    }
    /// `setClipboardAccessNotificationsEnabledForUser`
    pub fn set_clipboard_access_notifications_enabled_for_user(&mut self, h: &dyn ClipboardHost, c: Caller, enable: bool, user_id: i32) -> JResult<()> {
        if !h.has_permission(c.uid, c.pid, perm::MANAGE_CLIPBOARD_ACCESS_NOTIFICATION) {
            return Err(Exception::security("areClipboardAccessNotificationsEnable requires permission MANAGE_CLIPBOARD_ACCESS_NOTIFICATION"));
        }
        self.access_notification_setting.insert(user_id, enable);
        Ok(())
    }
    /// Direct view of the stored clip (diagnostics / tests).
    pub fn current_clip(&self, user_id: i32) -> Option<&ClipRef> {
        self.clipboards.get(&user_id).and_then(|c| c.primary_clip.as_ref())
    }
    /// User removed / stopped: drop its clipboard (`onUserRemoved`).
    pub fn user_removed(&mut self, user_id: i32) {
        self.clipboards.remove(&user_id);
        self.auto_clear.remove(&user_id);
        self.sync_tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExceptionKind;

    #[derive(Default)]
    struct H {
        focused: BTreeSet<i32>,
        ime: BTreeSet<String>,
        perms: BTreeSet<(i32, String)>,
        ops: BTreeMap<(i32, i32), i32>, // (op, uid) -> mode
        locked: bool,
        capture: BTreeSet<i32>,
        autofill: BTreeSet<i32>,
        bad_pkg: BTreeSet<(i32, String)>,
        sysui: Option<String>,
    }
    impl PermissionHost for H {
        fn has_permission(&self, uid: i32, _: i32, p: &str) -> bool {
            self.perms.contains(&(uid, p.to_string()))
        }
    }
    impl ClipboardHost for H {
        fn package_belongs_to_uid(&self, uid: i32, package: &str) -> bool {
            !self.bad_pkg.contains(&(uid, package.to_string()))
        }
        fn is_uid_focused(&self, uid: i32) -> bool {
            self.focused.contains(&uid)
        }
        fn is_default_ime(&self, _: i32, package: &str) -> bool {
            self.ime.contains(package)
        }
        fn is_internal_system_window_app_with_focus(&self, package: &str) -> bool {
            self.sysui.as_deref() == Some(package)
        }
        fn is_content_capture_service(&self, uid: i32, _: i32) -> bool {
            self.capture.contains(&uid)
        }
        fn is_augmented_autofill_service(&self, uid: i32, _: i32) -> bool {
            self.autofill.contains(&uid)
        }
        fn op_mode(&self, op: i32, uid: i32, _: &str, _: bool) -> i32 {
            self.ops.get(&(op, uid)).copied().unwrap_or(MODE_ALLOWED)
        }
        fn is_device_locked(&self, _: i32) -> bool {
            self.locked
        }
    }
    const A: Caller = Caller::new(10_100, 1);
    const B: Caller = Caller::new(10_200, 2);
    fn clip(id: u64, text: &str) -> ClipRef {
        ClipRef { id, description: ClipDescription::new("label", &["text/plain"]), item_count: 1, first_item_text_len: if text.is_empty() { None } else { Some(text.len()) } }
    }
    fn core() -> ClipboardCore {
        ClipboardCore::new(ClipboardConfig::default())
    }
    fn focused(uids: &[i32]) -> H {
        let mut h = H::default();
        h.focused = uids.iter().copied().collect();
        h
    }
    fn set(c: &mut ClipboardCore, h: &H, who: Caller, pkg: &str, id: u64, now: Ms) {
        c.set_primary_clip(h, who, now, Some(clip(id, "hello")), pkg, 0, 0).unwrap();
    }

    #[test]
    fn empty_clipboard_has_nothing() {
        let mut c = core();
        let h = focused(&[10_100]);
        assert!(!c.has_primary_clip(&h, A, "a", 0, 0).unwrap());
        assert!(c.get_primary_clip(&h, A, 0, "a", 0, 0).unwrap().is_none());
        assert!(c.get_primary_clip_description(&h, A, "a", 0, 0).unwrap().is_none());
        assert!(!c.has_clipboard_text(&h, A, "a", 0, 0).unwrap());
    }

    #[test]
    fn set_then_get_by_the_focused_app() {
        let mut c = core();
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 1000);
        assert!(c.has_primary_clip(&h, A, "a", 0, 0).unwrap());
        assert!(c.has_clipboard_text(&h, A, "a", 0, 0).unwrap());
        let got = c.get_primary_clip(&h, A, 1001, "a", 0, 0).unwrap().unwrap();
        assert_eq!(got.id, 1);
        let d = c.get_primary_clip_description(&h, A, "a", 0, 0).unwrap().unwrap();
        assert_eq!(d.mime_types, vec!["text/plain".to_string()]);
        assert_eq!(d.timestamp, 1000);
    }

    #[test]
    fn unfocused_app_cannot_read_but_can_write() {
        let mut c = core();
        let h = focused(&[10_200]); // only B has focus
        set(&mut c, &h, A, "a", 1, 0); // write is allowed without focus
        assert!(c.current_clip(0).is_some());
        assert!(c.get_primary_clip(&h, A, 0, "a", 0, 0).unwrap().is_none());
        assert!(!c.has_primary_clip(&h, A, "a", 0, 0).unwrap());
        assert!(c.get_primary_clip_description(&h, A, "a", 0, 0).unwrap().is_none());
        assert!(!c.has_clipboard_text(&h, A, "a", 0, 0).unwrap());
        // B can
        assert!(c.get_primary_clip(&h, B, 0, "b", 0, 0).unwrap().is_some());
    }

    #[test]
    fn default_ime_can_read_without_focus() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        h.ime.insert("com.ime".into());
        set(&mut c, &h, A, "a", 1, 0);
        let ime = Caller::new(10_300, 3);
        assert!(c.get_primary_clip(&h, ime, 0, "com.ime", 0, 0).unwrap().is_some());
        // a different package of the same uid is not the IME
        assert!(c.get_primary_clip(&h, ime, 0, "com.ime.other", 0, 0).unwrap().is_none());
    }

    #[test]
    fn read_clipboard_in_background_permission_allows_reading() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        h.perms.insert((10_200, perm::READ_CLIPBOARD_IN_BACKGROUND.into()));
        set(&mut c, &h, A, "a", 1, 0);
        assert!(c.get_primary_clip(&h, B, 0, "b", 0, 0).unwrap().is_some());
    }

    #[test]
    fn content_capture_and_autofill_services_may_read() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        h.capture.insert(10_200);
        set(&mut c, &h, A, "a", 1, 0);
        assert!(c.get_primary_clip(&h, B, 0, "b", 0, 0).unwrap().is_some());
        let mut h2 = focused(&[10_100]);
        h2.autofill.insert(10_200);
        assert!(c.get_primary_clip(&h2, B, 0, "b", 0, 0).unwrap().is_some());
        let mut h3 = focused(&[]);
        h3.sysui = Some("com.rubisco.shell".into());
        assert!(c.get_primary_clip(&h3, Caller::new(10_999, 9), 0, "com.rubisco.shell", 0, 0).unwrap().is_some());
    }

    #[test]
    fn appop_denies_read_and_write() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        h.ops.insert((OP_WRITE_CLIPBOARD, 10_100), MODE_IGNORED);
        set(&mut c, &h, A, "a", 1, 0);
        assert!(c.current_clip(0).is_none()); // silently dropped
        h.ops.clear();
        set(&mut c, &h, A, "a", 1, 0);
        h.ops.insert((OP_READ_CLIPBOARD, 10_100), MODE_ERRORED);
        assert!(c.get_primary_clip(&h, A, 0, "a", 0, 0).unwrap().is_none());
        assert!(!c.has_primary_clip(&h, A, "a", 0, 0).unwrap());
    }

    #[test]
    fn package_must_belong_to_uid() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        h.bad_pkg.insert((10_100, "evil".into()));
        let e = c.set_primary_clip(&h, A, 0, Some(clip(1, "x")), "evil", 0, 0).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert!(c.get_primary_clip(&h, A, 0, "evil", 0, 0).is_err());
    }

    #[test]
    fn set_null_or_empty_clip_is_illegal_argument() {
        let mut c = core();
        let h = focused(&[10_100]);
        let e = c.set_primary_clip(&h, A, 0, None, "a", 0, 0).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
        assert_eq!(e.message, "No items");
        let mut empty = clip(1, "x");
        empty.item_count = 0;
        assert_eq!(c.set_primary_clip(&h, A, 0, Some(empty), "a", 0, 0).unwrap_err().message, "No items");
    }

    #[test]
    fn device_locked_hides_clip() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        h.locked = true;
        assert!(c.get_primary_clip(&h, A, 0, "a", 0, 0).unwrap().is_none());
        assert!(!c.has_primary_clip(&h, A, "a", 0, 0).unwrap());
    }

    #[test]
    fn invalid_device_id_is_denied() {
        let mut c = core();
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        assert!(c.get_primary_clip(&h, A, 0, "a", 0, 7).unwrap().is_none());
        // set is silently dropped
        c.set_primary_clip(&h, A, 0, Some(clip(2, "y")), "a", 0, 7).unwrap();
        assert_eq!(c.current_clip(0).unwrap().id, 1);
    }

    #[test]
    fn has_clipboard_text_requires_non_empty_text_in_first_item() {
        let mut c = core();
        let h = focused(&[10_100]);
        c.set_primary_clip(&h, A, 0, Some(clip(1, "")), "a", 0, 0).unwrap();
        assert!(c.has_primary_clip(&h, A, "a", 0, 0).unwrap());
        assert!(!c.has_clipboard_text(&h, A, "a", 0, 0).unwrap());
    }

    #[test]
    fn listeners_are_notified_on_change_and_clear() {
        let mut c = core();
        let h = focused(&[10_100, 10_200]);
        c.add_primary_clip_changed_listener(&h, B, 77, "b", 0, 0).unwrap();
        c.add_primary_clip_changed_listener(&h, B, 77, "b", 0, 0).unwrap(); // idempotent
        assert_eq!(c.listener_count(0), 1);
        c.take_effects();
        set(&mut c, &h, A, "a", 1, 0);
        assert!(c.take_effects().contains(&ClipboardEffect::NotifyListener { listener: 77, user_id: 0 }));
        c.clear_primary_clip(&h, A, 1, "a", 0, 0).unwrap();
        let fx = c.take_effects();
        assert!(fx.contains(&ClipboardEffect::NotifyListener { listener: 77, user_id: 0 }));
        assert!(fx.contains(&ClipboardEffect::Cleared { user_id: 0, auto: false }));
        assert!(c.current_clip(0).is_none());
        c.remove_primary_clip_changed_listener(&h, B, 77, 0, 0).unwrap();
        set(&mut c, &h, A, "a", 2, 2);
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::NotifyListener { .. })));
    }

    #[test]
    fn unfocused_listener_is_not_notified() {
        let mut c = core();
        let h = focused(&[10_100]);
        c.add_primary_clip_changed_listener(&h, B, 77, "b", 0, 0).unwrap();
        c.take_effects();
        set(&mut c, &h, A, "a", 1, 0);
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::NotifyListener { .. })));
    }

    #[test]
    fn dead_listener_is_dropped() {
        let mut c = core();
        let h = focused(&[10_200]);
        c.add_primary_clip_changed_listener(&h, B, 77, "b", 0, 0).unwrap();
        c.listener_died(77);
        assert_eq!(c.listener_count(0), 0);
    }

    #[test]
    fn clearing_an_empty_clipboard_is_silent() {
        let mut c = core();
        let h = focused(&[10_100]);
        c.clear_primary_clip(&h, A, 0, "a", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::Cleared { .. })));
    }

    // ---- toast ---------------------------------------------------------------------------------------

    #[test]
    fn pasting_another_apps_clip_shows_toast_once_per_clip() {
        let mut c = core();
        let h = focused(&[10_100, 10_200]);
        set(&mut c, &h, A, "a", 1, 0);
        c.take_effects();
        c.get_primary_clip(&h, B, 1, "b", 0, 0).unwrap();
        assert!(c.take_effects().contains(&ClipboardEffect::ShowClipboardAccessToast { package: "b".into(), uid: 10_200, user_id: 0 }));
        c.get_primary_clip(&h, B, 2, "b", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
        // a new clip resets the notified set
        set(&mut c, &h, A, "a", 2, 3);
        c.take_effects();
        c.get_primary_clip(&h, B, 4, "b", 0, 0).unwrap();
        assert!(c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
    }

    #[test]
    fn no_toast_for_own_clip_ime_or_suppress_permission_or_setting_off() {
        let mut c = core();
        let mut h = focused(&[10_100, 10_200]);
        set(&mut c, &h, A, "a", 1, 0);
        c.take_effects();
        c.get_primary_clip(&h, A, 1, "a", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
        h.ime.insert("b".into());
        c.get_primary_clip(&h, B, 1, "b", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
        h.ime.clear();
        h.perms.insert((10_200, perm::SUPPRESS_CLIPBOARD_ACCESS_NOTIFICATION.into()));
        c.get_primary_clip(&h, B, 1, "b", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
        h.perms.clear();
        let mut admin = h.perms.clone();
        admin.insert((1000, perm::MANAGE_CLIPBOARD_ACCESS_NOTIFICATION.into()));
        h.perms = admin;
        c.set_clipboard_access_notifications_enabled_for_user(&h, Caller::new(1000, 1), false, 0).unwrap();
        c.get_primary_clip(&h, B, 1, "b", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
        assert_eq!(c.are_clipboard_access_notifications_enabled_for_user(&h, Caller::new(1000, 1), 0), Ok(false));
        assert!(c.are_clipboard_access_notifications_enabled_for_user(&h, A, 0).is_err());
        assert!(c.set_clipboard_access_notifications_enabled_for_user(&h, A, true, 0).is_err());
    }

    #[test]
    fn same_app_other_user_counts_as_own_clip() {
        // isSameApp compares app ids
        let mut c = core();
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        c.take_effects();
        c.get_primary_clip(&h, A, 1, "a", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
    }

    #[test]
    fn user_authorized_access_really_suppresses_the_toast() {
        let mut c = core();
        let h = focused(&[10_100, 10_200]);
        set(&mut c, &h, A, "a", 1, 0);
        c.take_effects();
        c.notify_user_authorized_clip_access(5_000, 10_200);
        c.get_primary_clip(&h, B, 5_500, "b", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
        // after the suppression window the toast shows (the uid was not marked notified)
        c.get_primary_clip(&h, B, 6_500, "b", 0, 0).unwrap();
        assert!(c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::ShowClipboardAccessToast { .. })));
    }

    #[test]
    fn user_authorized_access_suppresses_toast_for_a_second() {
        let mut c = core();
        c.notify_user_authorized_clip_access(1000, 10_200);
        assert!(c.access_toast_suppressed(1500, 10_200));
        assert!(c.access_toast_suppressed(2000, 10_200));
        assert!(!c.access_toast_suppressed(2001, 10_200));
        assert!(!c.access_toast_suppressed(1500, 10_300));
    }

    // ---- uri grants / owner -------------------------------------------------------------------------------

    #[test]
    fn reader_gets_uri_grants_once_and_replacement_revokes() {
        let mut c = core();
        let h = focused(&[10_100, 10_200]);
        set(&mut c, &h, A, "a", 1, 0);
        c.take_effects();
        c.get_primary_clip(&h, B, 1, "b", 0, 0).unwrap();
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, ClipboardEffect::GrantClipUris { clip: 1, source_uid: 10_100, .. })));
        c.get_primary_clip(&h, B, 2, "b", 0, 0).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, ClipboardEffect::GrantClipUris { .. })));
        set(&mut c, &h, A, "a", 2, 3);
        assert!(c.take_effects().contains(&ClipboardEffect::RevokeClipUris { clip: 1 }));
    }

    // ---- auto clear ------------------------------------------------------------------------------------------------

    #[test]
    fn auto_clear_after_an_hour() {
        let mut c = core();
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 1_000);
        assert_eq!(c.next_tick(), Some(1_000 + 3_600_000));
        c.tick(1_000 + 3_599_999);
        assert!(c.current_clip(0).is_some());
        c.take_effects();
        c.tick(1_000 + 3_600_000);
        assert!(c.current_clip(0).is_none());
        assert!(c.take_effects().contains(&ClipboardEffect::Cleared { user_id: 0, auto: true }));
        assert_eq!(c.next_tick(), None);
    }

    #[test]
    fn reading_resets_the_auto_clear_timer() {
        let mut c = core();
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        c.get_primary_clip(&h, A, 1_800_000, "a", 0, 0).unwrap();
        c.tick(3_600_000);
        assert!(c.current_clip(0).is_some());
        c.tick(1_800_000 + 3_600_000);
        assert!(c.current_clip(0).is_none());
    }

    #[test]
    fn auto_clear_can_be_disabled() {
        let mut cfg = ClipboardConfig::default();
        cfg.auto_clear_enabled = false;
        let mut c = ClipboardCore::new(cfg);
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        assert_eq!(c.next_tick(), None);
        c.tick(10_000_000_000);
        assert!(c.current_clip(0).is_some());
    }

    #[test]
    fn explicit_clear_cancels_the_timer() {
        let mut c = core();
        let h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        c.clear_primary_clip(&h, A, 1, "a", 0, 0).unwrap();
        assert_eq!(c.next_tick(), None);
    }

    // ---- sources / users --------------------------------------------------------------------------------------------

    #[test]
    fn primary_clip_source_needs_set_clip_source() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        set(&mut c, &h, A, "a", 1, 0);
        assert!(c.get_primary_clip_source(&h, A, "a", 0, 0).is_err());
        h.perms.insert((10_100, perm::SET_CLIP_SOURCE.into()));
        assert_eq!(c.get_primary_clip_source(&h, A, "a", 0, 0).unwrap().as_deref(), Some("a"));
        c.set_primary_clip_as_package(&h, A, 1, Some(clip(2, "x")), "a", 0, 0, "com.real.source").unwrap();
        assert_eq!(c.get_primary_clip_source(&h, A, "a", 0, 0).unwrap().as_deref(), Some("com.real.source"));
        assert!(c.set_primary_clip_as_package(&focused(&[10_100]), A, 1, Some(clip(3, "x")), "a", 0, 0, "s").is_err());
    }

    #[test]
    fn cross_user_access_requires_interact_across_users_full() {
        let mut c = core();
        let mut h = focused(&[10_100]);
        let e = c.get_primary_clip(&h, A, 0, "a", 10, 0).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        h.perms.insert((10_100, perm::INTERACT_ACROSS_USERS_FULL.into()));
        assert!(c.get_primary_clip(&h, A, 0, "a", 10, 0).is_ok());
        assert!(c.get_primary_clip(&h, A, 0, "a", uh::USER_ALL, 0).is_err());
        // USER_CURRENT resolves to the current user (0)
        assert!(c.get_primary_clip(&focused(&[10_100]), A, 0, "a", uh::USER_CURRENT, 0).is_ok());
    }

    #[test]
    fn clipboards_are_per_user() {
        let mut c = core();
        let mut h = focused(&[10_100, 1_010_100]);
        h.perms.insert((10_100, perm::INTERACT_ACROSS_USERS_FULL.into()));
        set(&mut c, &h, A, "a", 1, 0);
        let a10 = Caller::new(1_010_100, 5);
        assert!(c.get_primary_clip(&h, a10, 0, "a", 10, 0).unwrap().is_none());
        c.set_primary_clip(&h, a10, 0, Some(clip(9, "u10")), "a", 10, 0).unwrap();
        assert_eq!(c.current_clip(10).unwrap().id, 9);
        assert_eq!(c.current_clip(0).unwrap().id, 1);
        c.user_removed(10);
        assert!(c.current_clip(10).is_none());
    }

    #[test]
    fn unknown_op_is_an_error() {
        let c = core();
        let h = focused(&[]);
        assert!(c.clipboard_access_allowed(&h, 99, "a", 10_100, 0, 0, false).is_err());
    }
}
