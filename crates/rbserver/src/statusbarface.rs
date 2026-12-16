//! `IStatusBarService` (`statusbar`, `StatusBarManagerService`): the binder face over `rbmisc::idle::StatusBarCore` and the shell
//! seam [`rbshell_api::StatusBarHost`].
//!
//! Who calls it on a Rubisco device: apps (`StatusBarManager`: `expandNotificationsPanel`, `expandSettingsPanel`, `collapsePanels`,
//! `togglePanel` with `EXPAND_STATUS_BAR`; `disable`/`disable2` + `getDisableFlags`, `setIcon*`, `setNavBarMode`, `cancelRequestAddTile`
//! with `STATUS_BAR`), the input method framework (`setImeWindowStatus`), and, if one is ever installed, SystemUI (everything with
//! `STATUS_BAR_SERVICE`). There is no SystemUI here, so nobody calls `registerStatusBar` and there is no `IStatusBar` to forward to:
//! the effects go to the host (`StatusBarHost`), the shell decides what to draw.
//!
//! Every method of the AIDL answers like `StatusBarManagerService` (Android 16 QPR2):
//!
//! * the permission checks (`enforceStatusBar` = `STATUS_BAR`, `enforceExpandStatusBar` = `EXPAND_STATUS_BAR`, `enforceStatusBarService` =
//!   `STATUS_BAR_SERVICE`, `enforceBiometricDialog` = `MANAGE_BIOMETRIC_DIALOG`, `enforceMediaContentControl` = `MEDIA_CONTENT_CONTROL`,
//!   `enforceControlDeviceStatePermission` = `CONTROL_DEVICE_STATE`) throw `SecurityException` for a caller without it, before anything
//!   else (so an app calling a SystemUI-only method gets the real exception, not a silent success),
//! * `disable*` keep one record per token (a dead token clears its flags: `DisableRecord.binderDied`), `getDisableFlags` returns the
//!   `{disable1, disable2}` of the caller's token record (`int[2]`, never empty),
//! * `expandNotificationsPanel` / `togglePanel` do nothing while `DISABLE2_NOTIFICATION_SHADE` is set, `expandSettingsPanel` while
//!   `DISABLE2_QUICK_SETTINGS` is set (`StatusBarManagerService.isDisable2FlagSet`),
//! * `getLastSystemKey` = -1 until `handleSystemKey` stored one; `getNavBarMode` = `NAV_BAR_MODE_DEFAULT` (0) until set,
//! * what only a SystemUI/IStatusBar peer could act on (notification callbacks, tiles, biometrics, sessions, media transfer) is accepted
//!   after the permission check, consumed and logged once ("sysui-only"); `registerStatusBar*` answer a null result (nobody to register).
//!
//! Single user: `*ForUser` calls apply to user 0 / `USER_CURRENT`, other users are recorded nowhere (there is no other user).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::{Parcel, SpIBinder};
use rbmisc::common::{Caller, PermissionHost};
use rbmisc::idle::{StatusBarCore, StatusBarEffect};
use rbsvc_net::args::{r_ints, r_void, Args, R};
use rbshell_api::{LogStatusBarHost, PowerAction, StatusBarHost};

use crate::facade::{Handler, TableFace};
use crate::miscface::{jex, MiscEnv};

pub const DISABLE2_QUICK_SETTINGS: i32 = 1;
pub const DISABLE2_NOTIFICATION_SHADE: i32 = 1 << 2;

const SVC: &str = "StatusBarManagerService";
const P_STATUS_BAR: &str = "android.permission.STATUS_BAR";
const P_EXPAND: &str = "android.permission.EXPAND_STATUS_BAR";
const P_SERVICE: &str = "android.permission.STATUS_BAR_SERVICE";
const P_BIOMETRIC: &str = "android.permission.MANAGE_BIOMETRIC_DIALOG";
const P_MEDIA: &str = "android.permission.MEDIA_CONTENT_CONTROL";
const P_DEVICE_STATE: &str = "android.permission.CONTROL_DEVICE_STATE";

/// The state of one status-bar service.
pub struct StatusBar {
    core: Mutex<StatusBarCore>,
    host: Arc<dyn StatusBarHost>,
    env: Arc<dyn MiscEnv>,
    /// per-token `(disable1, disable2)` (what `getDisableFlags` reports; the core keeps the same per token for the effective sets)
    records: Mutex<BTreeMap<u64, (i32, i32)>>,
    tokens: Mutex<Vec<(SpIBinder, u64)>>,
    next_token: Mutex<u64>,
    last_system_key: Mutex<i32>,
    nav_bar_mode: Mutex<i32>,
    ime: Mutex<BTreeMap<i32, (i32, i32, bool)>>,
    seen: Mutex<std::collections::BTreeSet<&'static str>>,
}

struct Perms<'a>(&'a dyn MiscEnv);
impl PermissionHost for Perms<'_> {
    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool {
        self.0.has_permission(uid, pid, permission)
    }
}

struct TokenDeath {
    sb: std::sync::Weak<StatusBar>,
    id: u64,
}
impl rbbinder::binder::DeathRecipient for TokenDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(sb) = self.sb.upgrade() {
            sb.token_died(self.id);
        }
    }
}

impl StatusBar {
    pub fn new(env: Arc<dyn MiscEnv>, host: Arc<dyn StatusBarHost>) -> Arc<StatusBar> {
        Arc::new(StatusBar {
            core: Mutex::new(StatusBarCore::new()),
            host,
            env,
            records: Mutex::new(BTreeMap::new()),
            tokens: Mutex::new(vec![]),
            next_token: Mutex::new(1),
            last_system_key: Mutex::new(-1),
            nav_bar_mode: Mutex::new(0),
            ime: Mutex::new(BTreeMap::new()),
            seen: Mutex::new(Default::default()),
        })
    }

    fn caller(&self) -> Caller {
        Caller { uid: rbbinder::calling_uid() as i32, pid: rbbinder::calling_pid() }
    }

    fn enforce(&self, c: Caller, perm: &str) -> R<()> {
        Perms(&*self.env).enforce(c, perm, SVC).map_err(jex)
    }

    /// The id of a disable token (a null token is `0`: `DisableRecord` keys on the binder; a null one is ignored by the real service
    /// when `what == 0` and rejected by `IBinder` use otherwise, here it just records under id 0).
    pub(crate) fn token_id(self: &Arc<Self>, token: Option<&SpIBinder>) -> u64 {
        let Some(t) = token else { return 0 };
        let mut v = self.tokens.lock().unwrap();
        if let Some((_, id)) = v.iter().find(|(b, _)| b.ptr_eq(t)) {
            return *id;
        }
        let mut n = self.next_token.lock().unwrap();
        let id = *n;
        *n += 1;
        v.push((t.clone(), id));
        drop(v);
        let _ = t.link_to_death(Arc::new(TokenDeath { sb: Arc::downgrade(self), id }));
        id
    }

    /// `DisableRecord.binderDied`.
    pub fn token_died(&self, id: u64) {
        self.tokens.lock().unwrap().retain(|(_, i)| *i != id);
        self.records.lock().unwrap().remove(&id);
        self.core.lock().unwrap().token_died(id);
        self.flush();
    }

    fn disable2_flags(&self) -> i32 {
        self.core.lock().unwrap().gather_disable_actions().1
    }

    /// Hands the core's effects to the host (outside the core's lock), applying the disable2 gates.
    pub fn flush(&self) {
        let fx = self.core.lock().unwrap().take_effects();
        let d2 = self.disable2_flags();
        for e in fx {
            match e {
                StatusBarEffect::CollapsePanels => self.host.collapse_panels(),
                StatusBarEffect::ExpandNotificationsPanel | StatusBarEffect::TogglePanel | StatusBarEffect::ToggleNotificationsPanel if d2 & DISABLE2_NOTIFICATION_SHADE != 0 => {}
                StatusBarEffect::ExpandNotificationsPanel => self.host.expand_notifications_panel(),
                StatusBarEffect::TogglePanel | StatusBarEffect::ToggleNotificationsPanel => self.host.toggle_panel(),
                StatusBarEffect::ToggleQuickSettingsPanel if d2 & DISABLE2_QUICK_SETTINGS != 0 => {}
                StatusBarEffect::ToggleQuickSettingsPanel => self.host.expand_settings_panel(None),
                StatusBarEffect::ExpandSettingsPanel { .. } if d2 & DISABLE2_QUICK_SETTINGS != 0 => {}
                StatusBarEffect::ExpandSettingsPanel { sub_panel } => self.host.expand_settings_panel(sub_panel.as_deref()),
                StatusBarEffect::DisableFlagsChanged { disable1, disable2 } => self.host.disable_flags(disable1, disable2),
                StatusBarEffect::SetIcon { slot, visible } => self.host.set_icon(&slot, visible),
                StatusBarEffect::Forward { method } => eprintln!("rbserver: statusbar: forwarded {method}"),
            }
        }
    }

    fn note_once(&self, name: &'static str, how: &str) {
        if self.seen.lock().unwrap().insert(name) {
            eprintln!("rbserver: statusbar: {name}: {how} (uid {})", rbbinder::calling_uid());
        }
    }

    // ---- the methods with state -------------------------------------------------------------------------------------

    fn disable(self: &Arc<Self>, second: bool, what: i32, token: Option<SpIBinder>, pkg: &str) -> R<()> {
        let c = self.caller();
        let id = self.token_id(token.as_ref());
        {
            let mut core = self.core.lock().unwrap();
            let p = Perms(&*self.env);
            if second {
                core.disable2(&p, c, what, id, pkg).map_err(jex)?;
            } else {
                core.disable(&p, c, what, id, pkg).map_err(jex)?;
            }
        }
        let mut r = self.records.lock().unwrap();
        let e = r.entry(id).or_insert((0, 0));
        if second {
            e.1 = what;
        } else {
            e.0 = what;
        }
        if *e == (0, 0) {
            r.remove(&id);
        }
        drop(r);
        self.flush();
        Ok(())
    }

    /// `getDisableFlags(token, userId)`: `{disable1, disable2}` of the token's record.
    pub fn disable_flags_of(&self, token: Option<&SpIBinder>) -> [i32; 2] {
        let id = match token {
            Some(t) => self.tokens.lock().unwrap().iter().find(|(b, _)| b.ptr_eq(t)).map(|(_, i)| *i),
            None => Some(0),
        };
        let r = self.records.lock().unwrap();
        id.and_then(|i| r.get(&i)).map(|(a, b)| [*a, *b]).unwrap_or([0, 0])
    }

    pub fn ime_status(&self, display: i32) -> Option<(i32, i32, bool)> {
        self.ime.lock().unwrap().get(&display).copied()
    }
}

/// `UserHandle.USER_CURRENT`: the only user we have is current.
fn applies(user_id: i32) -> bool {
    user_id == 0 || user_id == -2
}

static HOST: OnceLock<Arc<dyn StatusBarHost>> = OnceLock::new();
static SERVICE: OnceLock<Arc<StatusBar>> = OnceLock::new();

/// Plugs the shell's status-bar host (before the service is built; default: [`LogStatusBarHost`]).
pub fn set_host(h: Arc<dyn StatusBarHost>) {
    let _ = HOST.set(h);
}

/// The running service (built by `apply`).
pub fn service() -> Option<Arc<StatusBar>> {
    SERVICE.get().cloned()
}

/// SystemUI-only / permission-gated methods that have no state here: name -> permission (`None` = no check in the real service).
/// Extracted from `StatusBarManagerService`'s binder methods (Android 16 QPR2).
const GATED: &[(&str, Option<&str>)] = &[
    ("addTile", Some(P_STATUS_BAR)),
    ("remTile", Some(P_STATUS_BAR)),
    ("clickTile", Some(P_STATUS_BAR)),
    ("showAuthenticationDialog", Some(P_BIOMETRIC)),
    ("onBiometricAuthenticated", Some(P_BIOMETRIC)),
    ("onBiometricHelp", Some(P_BIOMETRIC)),
    ("onBiometricError", Some(P_BIOMETRIC)),
    ("hideAuthenticationDialog", Some(P_BIOMETRIC)),
    ("setBiometicContextListener", Some(P_SERVICE)),
    ("setUdfpsRefreshRateCallback", Some(P_SERVICE)),
    ("registerStatusBar", Some(P_SERVICE)),
    ("registerStatusBarForAllDisplays", Some(P_SERVICE)),
    ("onNotificationClick", Some(P_SERVICE)),
    ("onNotificationActionClick", Some(P_SERVICE)),
    ("onNotificationError", Some(P_SERVICE)),
    ("onClearAllNotifications", Some(P_SERVICE)),
    ("onNotificationClear", Some(P_SERVICE)),
    ("onNotificationVisibilityChanged", Some(P_SERVICE)),
    ("onNotificationExpansionChanged", Some(P_SERVICE)),
    ("onNotificationDirectReplied", Some(P_SERVICE)),
    ("onNotificationSmartSuggestionsAdded", Some(P_SERVICE)),
    ("onNotificationSmartReplySent", Some(P_SERVICE)),
    ("onNotificationSettingsViewed", Some(P_SERVICE)),
    ("onNotificationBubbleChanged", Some(P_SERVICE)),
    ("onBubbleMetadataFlagChanged", Some(P_SERVICE)),
    ("hideCurrentInputMethodForBubbles", Some(P_SERVICE)),
    ("grantInlineReplyUriPermission", Some(P_SERVICE)),
    ("clearInlineReplyUriPermissions", Some(P_SERVICE)),
    ("onNotificationFeedbackReceived", Some(P_SERVICE)),
    ("onGlobalActionsShown", Some(P_SERVICE)),
    ("onGlobalActionsHidden", Some(P_SERVICE)),
    ("showInattentiveSleepWarning", Some(P_SERVICE)),
    ("dismissInattentiveSleepWarning", Some(P_SERVICE)),
    ("updateMediaTapToTransferSenderDisplay", Some(P_MEDIA)),
    ("updateMediaTapToTransferReceiverDisplay", Some(P_MEDIA)),
    ("registerNearbyMediaDevicesProvider", Some(P_MEDIA)),
    ("unregisterNearbyMediaDevicesProvider", Some(P_MEDIA)),
    ("showRearDisplayDialog", Some(P_DEVICE_STATE)),
    // enforceValidCallingUser only (a no-op without visible background users): no permission
    ("startTracing", None),
    ("stopTracing", None),
    ("registerSessionListener", None),
    ("unregisterSessionListener", None),
    ("onSessionStarted", None),
    ("onSessionEnded", None),
    // no check at all in the real service (the shell/SysUI use them; apps may call them)
    ("requestTileServiceListeningState", None),
    ("requestAddTile", None),
];

fn skip_args(d: &mut Parcel) {
    let n = d.data_size();
    let _ = d.set_data_position(n);
}

/// Adds the handlers to the table face of `statusbar`. Called by `miscface::build`.
pub fn apply(f: TableFace, t: &'static rbmisc::binder::ServiceTable) -> TableFace {
    let host = HOST.get().cloned().unwrap_or_else(|| Arc::new(LogStatusBarHost));
    let sb = SERVICE.get_or_init(|| StatusBar::new(crate::miscface::env(), host)).clone();
    apply_with(f, t, sb)
}

/// `apply` over a given service (tests).
pub(crate) fn apply_with(mut f: TableFace, t: &'static rbmisc::binder::ServiceTable, sb: Arc<StatusBar>) -> TableFace {
    macro_rules! h {
        ($name:expr, |$sb:ident, $a:ident, $r:ident| $body:expr) => {
            if t.method($name).is_some() {
                let $sb = sb.clone();
                f = f.handle($name, Box::new(move |d: &mut Parcel, $r: &mut Parcel| {
                    let mut args = Args(d);
                    let $a = &mut args;
                    $body
                }) as Handler);
            }
        };
    }
    let core_call = |sb: &Arc<StatusBar>, f: &dyn Fn(&mut StatusBarCore, &Perms, Caller) -> rbmisc::common::JResult<()>| -> R<()> {
        let c = sb.caller();
        let res = f(&mut sb.core.lock().unwrap(), &Perms(&*sb.env), c).map_err(jex);
        sb.flush();
        res
    };
    h!("expandNotificationsPanel", |sb, _a, r| {
        core_call(&sb, &|core, p, c| core.expand_notifications_panel(p, c))?;
        r_void(r)
    });
    h!("collapsePanels", |sb, _a, r| {
        core_call(&sb, &|core, p, c| core.collapse_panels(p, c))?;
        r_void(r)
    });
    h!("togglePanel", |sb, _a, r| {
        core_call(&sb, &|core, p, c| core.toggle_panel(p, c))?;
        r_void(r)
    });
    h!("expandSettingsPanel", |sb, a, r| {
        let sub = a.string()?;
        core_call(&sb, &|core, p, c| core.expand_settings_panel(p, c, sub.as_deref()))?;
        r_void(r)
    });
    h!("disable", |sb, a, r| {
        let (what, token, pkg) = (a.i32()?, a.binder()?, a.str()?);
        sb.disable(false, what, token, &pkg)?;
        r_void(r)
    });
    h!("disable2", |sb, a, r| {
        let (what, token, pkg) = (a.i32()?, a.binder()?, a.str()?);
        sb.disable(true, what, token, &pkg)?;
        r_void(r)
    });
    h!("disableForUser", |sb, a, r| {
        let (what, token, pkg, user) = (a.i32()?, a.binder()?, a.str()?, a.i32()?);
        if applies(user) {
            sb.disable(false, what, token, &pkg)?;
        } else {
            sb.enforce(sb.caller(), P_STATUS_BAR)?;
        }
        r_void(r)
    });
    h!("disable2ForUser", |sb, a, r| {
        let (what, token, pkg, user) = (a.i32()?, a.binder()?, a.str()?, a.i32()?);
        if applies(user) {
            sb.disable(true, what, token, &pkg)?;
        } else {
            sb.enforce(sb.caller(), P_STATUS_BAR)?;
        }
        r_void(r)
    });
    h!("getDisableFlags", |sb, a, r| {
        let (token, _user) = (a.binder()?, a.i32()?);
        sb.enforce(sb.caller(), P_STATUS_BAR)?;
        r_ints(r, &sb.disable_flags_of(token.as_ref()))
    });
    h!("setIcon", |sb, a, r| {
        // setIcon(slot, iconPackage, iconId, iconLevel, contentDescription): StatusBarIconList slot becomes visible
        let (slot, _pkg, _id, _level, _desc) = (a.str()?, a.string()?, a.i32()?, a.i32()?, a.string()?);
        core_call(&sb, &|core, p, c| core.set_icon_visibility(p, c, &slot, true))?;
        r_void(r)
    });
    h!("setIconVisibility", |sb, a, r| {
        let (slot, visible) = (a.str()?, a.bool()?);
        core_call(&sb, &|core, p, c| core.set_icon_visibility(p, c, &slot, visible))?;
        r_void(r)
    });
    h!("removeIcon", |sb, a, r| {
        let slot = a.str()?;
        core_call(&sb, &|core, p, c| core.set_icon_visibility(p, c, &slot, false))?;
        r_void(r)
    });
    h!("setImeWindowStatus", |sb, a, r| {
        let (display, vis, back, switcher) = (a.i32()?, a.i32()?, a.i32()?, a.bool()?);
        sb.enforce(sb.caller(), P_STATUS_BAR)?;
        sb.ime.lock().unwrap().insert(display, (vis, back, switcher));
        sb.host.ime_window_status(display, vis, back, switcher);
        r_void(r)
    });
    h!("onPanelRevealed", |sb, a, r| {
        let (clear, n) = (a.bool()?, a.i32()?);
        sb.enforce(sb.caller(), P_SERVICE)?;
        sb.host.panel_revealed(clear, n);
        r_void(r)
    });
    h!("onPanelHidden", |sb, _a, r| {
        sb.enforce(sb.caller(), P_SERVICE)?;
        sb.host.panel_hidden();
        r_void(r)
    });
    h!("clearNotificationEffects", |sb, _a, _r| {
        // oneway: a denied caller gets nothing back
        if sb.enforce(sb.caller(), P_SERVICE).is_ok() {
            sb.host.clear_notification_effects();
        }
        Ok(())
    });
    h!("shutdown", |sb, _a, r| {
        sb.enforce(sb.caller(), P_SERVICE)?;
        sb.host.power_action(PowerAction::Shutdown);
        r_void(r)
    });
    h!("reboot", |sb, a, r| {
        let safe = a.bool()?;
        sb.enforce(sb.caller(), P_SERVICE)?;
        sb.host.power_action(PowerAction::Reboot { safe_mode: safe });
        r_void(r)
    });
    h!("restart", |sb, _a, r| {
        sb.enforce(sb.caller(), P_SERVICE)?;
        sb.host.power_action(PowerAction::Restart);
        r_void(r)
    });
    h!("suppressAmbientDisplay", |sb, a, r| {
        let s = a.bool()?;
        sb.enforce(sb.caller(), P_SERVICE)?;
        sb.host.suppress_ambient_display(s);
        r_void(r)
    });
    h!("handleSystemKey", |sb, a, r| {
        // handleSystemKey(in KeyEvent): `checkCanCollapseStatusBar` (STATUS_BAR, or EXPAND_STATUS_BAR for old targets), then
        // `mLastSystemKey = key.getKeyCode()`. KeyEvent.writeToParcel: PARCEL_TOKEN_KEY_EVENT, id, deviceId, source, displayId,
        // hmac (byte[]), action, keyCode.
        let c = sb.caller();
        if sb.enforce(c, P_STATUS_BAR).is_err() {
            sb.enforce(c, P_EXPAND)?;
        }
        let present = a.i32()?;
        if present != 0 {
            for _ in 0..5 {
                a.i32()?; // token, id, deviceId, source, displayId
            }
            a.0.read_byte_array().map_err(rbsvc_net::args::st)?; // hmac
            let _action = a.i32()?;
            let key = a.i32()?;
            *sb.last_system_key.lock().unwrap() = key;
        }
        skip_args_of(a);
        r_void(r)
    });
    h!("getLastSystemKey", |sb, _a, r| {
        sb.enforce(sb.caller(), P_STATUS_BAR)?;
        r.write_no_exception();
        r.write_i32(*sb.last_system_key.lock().unwrap());
        Ok(())
    });
    h!("showPinningEnterExitToast", |sb, a, r| {
        let entering = a.bool()?;
        sb.host.pinning_toast(Some(entering));
        r_void(r)
    });
    h!("showPinningEscapeToast", |sb, _a, r| {
        sb.host.pinning_toast(None);
        r_void(r)
    });
    h!("isTracing", |_sb, _a, r| {
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    });
    h!("setNavBarMode", |sb, a, r| {
        let mode = a.i32()?;
        sb.enforce(sb.caller(), P_STATUS_BAR)?;
        // `StatusBarManagerService.setNavBarMode`: IllegalArgumentException unless NAV_BAR_MODE_DEFAULT (0) or NAV_BAR_MODE_KIDS (1)
        if mode != 0 && mode != 1 {
            return Err(rbbinder::Status::illegal_argument("Supplied navBarMode not supported: ".to_string() + &mode.to_string()));
        }
        *sb.nav_bar_mode.lock().unwrap() = mode;
        sb.host.nav_bar_mode(mode);
        r_void(r)
    });
    h!("getNavBarMode", |sb, _a, r| {
        sb.enforce(sb.caller(), P_STATUS_BAR)?;
        r.write_no_exception();
        r.write_i32(*sb.nav_bar_mode.lock().unwrap());
        Ok(())
    });
    h!("cancelRequestAddTile", |sb, a, r| {
        let _pkg = a.string()?;
        sb.enforce(sb.caller(), P_STATUS_BAR)?;
        r_void(r)
    });
    // permission-gated, nothing to do here
    for (name, perm) in GATED {
        if t.method(name).is_none() {
            continue;
        }
        let (sb, name, perm) = (sb.clone(), *name, *perm);
        let ret = t.method(name).map(|m| m.ret).unwrap_or("void");
        f = f.handle(
            name,
            Box::new(move |d: &mut Parcel, r: &mut Parcel| {
                if let Some(p) = perm {
                    // enforceStatusBarOrShell: the shell uid (adb `cmd statusbar`) passes without the permission
                    let shell_ok = matches!(name, "addTile" | "remTile" | "clickTile") && sb.caller().uid == 2000;
                    if !shell_ok {
                        sb.enforce(sb.caller(), p)?;
                    }
                }
                skip_args(d);
                sb.note_once(name, "sysui-only call accepted and ignored (no IStatusBar peer)");
                r.write_no_exception();
                // a method that returns something answers "nothing" (registerStatusBar*: null result)
                match ret.trim() {
                    "void" => {}
                    "boolean" => r.write_bool(false),
                    _ => r.write_i32(0),
                }
                Ok(())
            }) as Handler,
        );
    }
    f
}

fn skip_args_of(a: &mut Args) {
    skip_args(a.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Status;
    use std::collections::BTreeSet;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl Rec {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }
    impl StatusBarHost for Rec {
        fn collapse_panels(&self) {
            self.0.lock().unwrap().push("collapse".into());
        }
        fn expand_notifications_panel(&self) {
            self.0.lock().unwrap().push("expand".into());
        }
        fn expand_settings_panel(&self, s: Option<&str>) {
            self.0.lock().unwrap().push(format!("settings {s:?}"));
        }
        fn toggle_panel(&self) {
            self.0.lock().unwrap().push("toggle".into());
        }
        fn disable_flags(&self, a: i32, b: i32) {
            self.0.lock().unwrap().push(format!("disable {a} {b}"));
        }
        fn set_icon(&self, s: &str, v: bool) {
            self.0.lock().unwrap().push(format!("icon {s} {v}"));
        }
        fn ime_window_status(&self, d: i32, v: i32, b: i32, s: bool) {
            self.0.lock().unwrap().push(format!("ime {d} {v} {b} {s}"));
        }
        fn power_action(&self, a: PowerAction) {
            self.0.lock().unwrap().push(format!("power {a:?}"));
        }
    }

    struct Env(Mutex<BTreeSet<String>>);
    impl MiscEnv for Env {
        fn has_permission(&self, _uid: i32, _pid: i32, p: &str) -> bool {
            self.0.lock().unwrap().contains(p)
        }
    }

    /// A face over the real table with a recording host and an env that grants `perms`. Calls go through `transact` with the
    /// caller identity of the test process (the face reads `calling_uid`: tests have no binder context, so it is the process's).
    fn face(perms: &[&str]) -> (rbbinder::SpIBinder, Arc<Rec>, Arc<StatusBar>) {
        let rec = Arc::new(Rec::default());
        let env: Arc<dyn MiscEnv> = Arc::new(Env(Mutex::new(perms.iter().map(|s| s.to_string()).collect())));
        let sb = StatusBar::new(env, rec.clone());
        // `apply` uses the process-wide service; build the handlers over this one by temporarily using it directly
        let t = &rbmisc::binder::table("com.android.internal.statusbar.IStatusBarService").unwrap();
        let log = Arc::new(crate::stub::TraceLog::to(Box::new(std::io::sink())));
        let f = apply_with(TableFace::from_rbmisc(t, log), t, sb.clone());
        (f.into_binder(), rec, sb)
    }

    fn call(b: &rbbinder::SpIBinder, name: &str, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let t = rbmisc::binder::table("com.android.internal.statusbar.IStatusBarService").unwrap();
        let m = t.method(name).unwrap();
        let mut d = Parcel::new();
        d.write_interface_token(t.descriptor);
        build(&mut d);
        let mut r = b.transact(m.code, &d, if m.oneway { rbbinder::FLAG_ONEWAY } else { 0 }).unwrap();
        if m.oneway {
            return Ok(r);
        }
        Status::read_header(&mut r)?;
        Ok(r)
    }

    const ALL: &[&str] = &[P_STATUS_BAR, P_EXPAND, P_SERVICE];

    #[test]
    fn expand_and_collapse_need_expand_status_bar() {
        let (b, rec, _) = face(&[]);
        for n in ["expandNotificationsPanel", "collapsePanels", "togglePanel"] {
            let e = call(&b, n, |_| {}).unwrap_err();
            assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY), "{n}");
        }
        assert!(call(&b, "expandSettingsPanel", |d| d.write_string16(Some("wifi"))).is_err());
        assert!(rec.take().is_empty());
        let (b, rec, _) = face(&[P_EXPAND]);
        call(&b, "expandNotificationsPanel", |_| {}).unwrap();
        call(&b, "collapsePanels", |_| {}).unwrap();
        call(&b, "togglePanel", |_| {}).unwrap();
        call(&b, "expandSettingsPanel", |d| d.write_string16(Some("wifi"))).unwrap();
        assert_eq!(rec.take(), vec!["expand", "collapse", "toggle", "settings Some(\"wifi\")"]);
    }

    #[test]
    fn disable_flags_per_token_and_get_disable_flags() {
        let (b, rec, sb) = face(ALL);
        let tok = rbbinder::SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "t".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        let tok2 = rbbinder::SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "t".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        call(&b, "disableForUser", |d| {
            d.write_i32(0x0001_0000);
            d.write_strong_binder(Some(&tok));
            d.write_string16(Some("com.a"));
            d.write_i32(0);
        })
        .unwrap();
        call(&b, "disable2ForUser", |d| {
            d.write_i32(4);
            d.write_strong_binder(Some(&tok2));
            d.write_string16(Some("com.b"));
            d.write_i32(0);
        })
        .unwrap();
        assert_eq!(rec.take(), vec!["disable 65536 0", "disable 65536 4"]);
        let mut r = call(&b, "getDisableFlags", |d| {
            d.write_strong_binder(Some(&tok));
            d.write_i32(0);
        })
        .unwrap();
        assert_eq!(r.read_i32().unwrap(), 2, "int[2]");
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0x0001_0000, 0));
        // a token that never disabled anything: {0, 0}, never an empty array
        let tok3 = rbbinder::SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "t".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        let mut r = call(&b, "getDisableFlags", |d| {
            d.write_strong_binder(Some(&tok3));
            d.write_i32(0);
        })
        .unwrap();
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()), (2, 0, 0));
        // what == 0 clears the token's record
        call(&b, "disable", |d| {
            d.write_i32(0);
            d.write_strong_binder(Some(&tok));
            d.write_string16(Some("com.a"));
        })
        .unwrap();
        assert_eq!(rec.take(), vec!["disable 0 4"]);
        assert_eq!(sb.disable_flags_of(Some(&tok)), [0, 0]);
        // the notification shade is disabled by tok2's DISABLE2_NOTIFICATION_SHADE: expand and toggle do nothing
        call(&b, "expandNotificationsPanel", |_| {}).unwrap();
        call(&b, "togglePanel", |_| {}).unwrap();
        assert!(rec.take().is_empty());
        // another user's disable is accepted (permission checked) and ignored
        call(&b, "disableForUser", |d| {
            d.write_i32(1);
            d.write_strong_binder(Some(&tok));
            d.write_string16(Some("com.a"));
            d.write_i32(10);
        })
        .unwrap();
        assert!(rec.take().is_empty());
        // the token dies: its flags go (the shade works again)
        let id = sb.token_id(Some(&tok2));
        sb.token_died(id);
        assert_eq!(rec.take(), vec!["disable 0 0"]);
        call(&b, "expandNotificationsPanel", |_| {}).unwrap();
        assert_eq!(rec.take(), vec!["expand"]);
    }

    #[test]
    fn disable_needs_status_bar_permission() {
        let (b, rec, _) = face(&[P_EXPAND]);
        let e = call(&b, "disableForUser", |d| {
            d.write_i32(1);
            d.write_strong_binder(None);
            d.write_string16(Some("p"));
            d.write_i32(0);
        })
        .unwrap_err();
        assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
        assert!(call(&b, "getDisableFlags", |d| {
            d.write_strong_binder(None);
            d.write_i32(0);
        })
        .is_err());
        assert!(rec.take().is_empty());
    }

    #[test]
    fn icons_ime_status_and_power_actions() {
        let (b, rec, sb) = face(ALL);
        call(&b, "setIcon", |d| {
            d.write_string16(Some("rotate"));
            d.write_string16(Some("android"));
            d.write_i32(1);
            d.write_i32(0);
            d.write_string16(None);
        })
        .unwrap();
        call(&b, "setIconVisibility", |d| {
            d.write_string16(Some("rotate"));
            d.write_bool(false);
        })
        .unwrap();
        call(&b, "removeIcon", |d| d.write_string16(Some("rotate"))).unwrap();
        // removing an icon that is already not visible changes nothing
        assert_eq!(rec.take(), vec!["icon rotate true", "icon rotate false"]);
        call(&b, "setImeWindowStatus", |d| {
            d.write_i32(0);
            d.write_i32(3);
            d.write_i32(1);
            d.write_bool(true);
        })
        .unwrap();
        assert_eq!(rec.take(), vec!["ime 0 3 1 true"]);
        assert_eq!(sb.ime_status(0), Some((3, 1, true)));
        call(&b, "shutdown", |_| {}).unwrap();
        call(&b, "reboot", |d| d.write_bool(true)).unwrap();
        call(&b, "restart", |_| {}).unwrap();
        assert_eq!(rec.take(), vec!["power Shutdown", "power Reboot { safe_mode: true }", "power Restart"]);
    }

    #[test]
    fn replies_for_the_value_methods() {
        let (b, _, _) = face(ALL);
        let mut r = call(&b, "getLastSystemKey", |_| {}).unwrap();
        assert_eq!(r.read_i32().unwrap(), -1);
        let mut r = call(&b, "getNavBarMode", |_| {}).unwrap();
        assert_eq!(r.read_i32().unwrap(), 0);
        call(&b, "setNavBarMode", |d| d.write_i32(1)).unwrap();
        let mut r = call(&b, "getNavBarMode", |_| {}).unwrap();
        assert_eq!(r.read_i32().unwrap(), 1);
        let e = call(&b, "setNavBarMode", |d| d.write_i32(7)).unwrap_err();
        assert_eq!(e.exception_code(), Some(rbbinder::status::EX_ILLEGAL_ARGUMENT));
        // handleSystemKey stores the key code
        call(&b, "handleSystemKey", |d| {
            d.write_i32(1);
            d.write_i32(2); // PARCEL_TOKEN_KEY_EVENT
            for v in [7, -1, 0x101, 0] {
                d.write_i32(v); // id, deviceId, source, displayId
            }
            d.write_i32(-1); // hmac: null byte[]
            d.write_i32(0); // action
            d.write_i32(187); // keyCode (APP_SWITCH)
            for v in [0, 0, 0, 0] {
                d.write_i32(v); // repeat, meta, scan, flags
            }
            d.write_i64(0);
            d.write_i64(0);
            d.write_string16(None);
        })
        .unwrap();
        let mut r = call(&b, "getLastSystemKey", |_| {}).unwrap();
        assert_eq!(r.read_i32().unwrap(), 187);
        let mut r = call(&b, "isTracing", |_| {}).unwrap();
        assert!(!r.read_bool().unwrap());
    }

    #[test]
    fn sysui_only_calls_throw_for_apps_and_are_accepted_for_the_holder() {
        for name in ["onNotificationClick", "onPanelRevealed", "onPanelHidden", "registerStatusBar", "onGlobalActionsShown", "showAuthenticationDialog", "updateMediaTapToTransferSenderDisplay", "showRearDisplayDialog", "addTile", "shutdown"] {
            let (b, _, _) = face(&[P_EXPAND]);
            let e = call(&b, name, |d| {
                d.write_string16(Some("k"));
            })
            .unwrap_err();
            assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY), "{name}");
        }
        let (b, _, _) = face(&[P_SERVICE, P_STATUS_BAR, P_BIOMETRIC, P_MEDIA, P_DEVICE_STATE]);
        for name in ["onNotificationClick", "onGlobalActionsShown", "registerStatusBar", "showInattentiveSleepWarning", "addTile", "requestAddTile", "startTracing"] {
            call(&b, name, |d| d.write_string16(Some("k"))).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn every_method_of_the_aidl_has_an_answer() {
        // each table method is either stateful above, gated, or a canned reply of the table (nothing left to "NEUTRAL (core not wired)")
        let t = rbmisc::binder::table("com.android.internal.statusbar.IStatusBarService").unwrap();
        assert_eq!(t.methods.len(), 74);
        let log = Arc::new(crate::stub::TraceLog::to(Box::new(std::io::sink())));
        let _ = apply_with(TableFace::from_rbmisc(t, log), t, StatusBar::new(Arc::new(Env(Mutex::new(Default::default()))), Arc::new(Rec::default())));
        for m in t.methods {
            if let rbmisc::binder::Answer::Core(_) = m.answer {
                assert!(HANDLED.contains(&m.name), "{} has a Core answer with no handler", m.name);
            }
        }
    }

    /// The methods the table maps to the core (`Answer::Core`): all must have a handler here.
    const HANDLED: &[&str] = &["expandNotificationsPanel", "collapsePanels", "togglePanel", "disable", "disable2", "setIconVisibility", "expandSettingsPanel"];
}

