//! Delivering the result of an install or an uninstall to the `IntentSender` the app passed (`commit(statusReceiver)`,
//! `uninstall(..., statusReceiver, ...)`): the `fillIn` intent of `PackageInstallerSession.sendOnPackageInstalled`
//! / `sendOnUserActionRequired` (`PackageInstallerSession.java:6644-6720`) and `PackageInstallerService.PackageDeleteObserverAdapter`
//! (`:2250-2310`), sent with `IIntentSender.send` (a `oneway` AIDL method of the `IntentSender`'s binder, which in
//! Android is the activity manager's `PendingIntentRecord`).

use rbbinder::{FLAG_ONEWAY, Parcel, Parcelable, SpIBinder, Status};

use rbabi_intent::{Bundle, ComponentName, Intent};
use rbpm::host::StatusIntent;

use crate::traits::PendingIntentSender;

pub const IIINTENT_SENDER_DESCRIPTOR: &str = "android.content.IIntentSender";
/// `IIntentSender.send` (the only method).
pub const SEND: u32 = rbbinder::FIRST_CALL_TRANSACTION;

pub const EXTRA_STATUS: &str = "android.content.pm.extra.STATUS";
pub const EXTRA_STATUS_MESSAGE: &str = "android.content.pm.extra.STATUS_MESSAGE";
pub const EXTRA_PACKAGE_NAME: &str = "android.content.pm.extra.PACKAGE_NAME";
pub const EXTRA_SESSION_ID: &str = "android.content.pm.extra.SESSION_ID";
pub const EXTRA_LEGACY_STATUS: &str = "android.content.pm.extra.LEGACY_STATUS";
pub const EXTRA_OTHER_PACKAGE_NAME: &str = "android.content.pm.extra.OTHER_PACKAGE_NAME";
pub const EXTRA_PRE_APPROVAL: &str = "android.content.pm.extra.PRE_APPROVAL";
pub const EXTRA_INTENT: &str = "android.intent.extra.INTENT";
pub const STATUS_PENDING_USER_ACTION: i32 = -1;
pub const ACTION_CONFIRM_INSTALL: &str = "android.content.pm.action.CONFIRM_INSTALL";
pub const ACTION_CONFIRM_PRE_APPROVAL: &str = "android.content.pm.action.CONFIRM_PRE_APPROVAL";
pub const STATUS_SUCCESS: i32 = 0;

/// Converts an rbpm intent (action/data/type/categories/component/package/flags) to the wire intent.
pub fn to_wire_intent(i: &rbpm::intent::Intent) -> Intent {
    let mut w = Intent::new();
    w.set_action(i.action.as_deref());
    if let Some(d) = &i.data {
        w.set_data(Some(rbabi_intent::Uri::parse(&d.raw)));
    }
    w.set_type(i.type_.as_deref());
    for c in &i.categories {
        w.add_category(c);
    }
    w.set_component(i.component.as_ref().map(|c| ComponentName::new(&c.package, &c.class)));
    w.set_package(i.package.as_deref());
    w.set_flags(i.flags as i32);
    if let Some(s) = &i.selector {
        w.selector = Some(Box::new(to_wire_intent(s)));
    }
    w
}

/// The `fillIn` intent for a status: install final (`sendOnPackageInstalled`), pending user action
/// (`sendOnUserActionRequired` / `onUserActionRequired`) or uninstall final (`onPackageDeleted`).
pub fn fill_in_intent(s: &StatusIntent) -> Intent {
    let mut fill = Intent::new();
    let b: &mut Bundle = fill.extras_mut();
    if s.status == STATUS_PENDING_USER_ACTION {
        let confirm = s.confirm_intent.as_ref().map(to_wire_intent);
        let action = confirm.as_ref().and_then(|c| c.action.as_deref());
        let is_install = action == Some(ACTION_CONFIRM_INSTALL) || action == Some(ACTION_CONFIRM_PRE_APPROVAL);
        if is_install {
            b.put_int(EXTRA_SESSION_ID, s.session_id);
        } else if let Some(p) = &s.package_name {
            b.put_string(EXTRA_PACKAGE_NAME, p.clone());
        }
        b.put_int(EXTRA_STATUS, s.status);
        if is_install {
            // `sendOnUserActionRequired`: EXTRA_PRE_APPROVAL = the intent's action is CONFIRM_PRE_APPROVAL
            b.put_bool(EXTRA_PRE_APPROVAL, action == Some(ACTION_CONFIRM_PRE_APPROVAL));
        }
        if let Some(mut c) = confirm {
            if is_install {
                c.extras_mut().put_int(EXTRA_SESSION_ID, s.session_id);
            }
            let _ = b.put_parcelable(EXTRA_INTENT, &c);
        }
        return fill;
    }
    if s.pre_approval && s.status == STATUS_SUCCESS {
        // `dispatchSessionPreapproved`: session id, status, pre-approval flag, nothing else
        b.put_int(EXTRA_SESSION_ID, s.session_id);
        b.put_int(EXTRA_STATUS, STATUS_SUCCESS);
        b.put_bool(EXTRA_PRE_APPROVAL, true);
        return fill;
    }
    if let Some(p) = &s.package_name {
        b.put_string(EXTRA_PACKAGE_NAME, p.clone());
    }
    if s.session_id != -1 {
        b.put_int(EXTRA_SESSION_ID, s.session_id);
    }
    b.put_int(EXTRA_STATUS, s.status);
    b.put_string(EXTRA_STATUS_MESSAGE, s.message.clone().unwrap_or_default());
    b.put_int(EXTRA_LEGACY_STATUS, s.legacy_status);
    if s.session_id != -1 {
        b.put_bool(EXTRA_PRE_APPROVAL, s.pre_approval);
    }
    if let Some(o) = &s.other_package_name {
        b.put_string(EXTRA_OTHER_PACKAGE_NAME, o.clone());
    }
    fill
}

/// `IIntentSender.send(code, fillIn, null, null, null, null, null)` over the binder (`oneway`).
pub struct BinderIntentSender;

impl PendingIntentSender for BinderIntentSender {
    fn send(&self, target: &SpIBinder, fill_in: &Intent) -> Result<(), Status> {
        let mut d = Parcel::new();
        d.write_interface_token(IIINTENT_SENDER_DESCRIPTOR);
        d.write_i32(0); // code
        d.write_i32(1); // typed object
        fill_in.write_to_parcel(&mut d);
        d.write_string16(None); // resolvedType
        d.write_strong_binder(None); // whitelistToken
        d.write_strong_binder(None); // finishedReceiver
        d.write_string16(None); // requiredPermission
        d.write_i32(0); // options (null typed object)
        target.transact(SEND, &d, FLAG_ONEWAY).map(|_| ()).map_err(Status::Transport)
    }
}

/// Reads the arguments of an `IIntentSender.send` request (for fakes that stand in for the activity manager).
pub fn read_send_request(data: &mut Parcel) -> Result<(i32, Intent), Status> {
    data.enforce_interface(IIINTENT_SENDER_DESCRIPTOR);
    let code = data.read_i32().map_err(Status::Transport)?;
    let marker = data.read_i32().map_err(Status::Transport)?;
    if marker == 0 {
        return Ok((code, Intent::new()));
    }
    let intent = Intent::read_checked(data).map_err(|e| Status::Transport(e.status))?;
    Ok((code, intent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_status_extras_match_the_java_fill_in() {
        let s = StatusIntent {
            status: 0,
            message: Some("Success".into()),
            package_name: Some("a.b".into()),
            session_id: 7,
            legacy_status: 1,
            other_package_name: None,
            confirm_intent: None,
            pre_approval: false,
        };
        let i = fill_in_intent(&s);
        let e = i.extras.as_ref().unwrap();
        assert_eq!(e.get_int(EXTRA_STATUS), 0);
        assert_eq!(e.get_int(EXTRA_SESSION_ID), 7);
        assert_eq!(e.get_int(EXTRA_LEGACY_STATUS), 1);
        assert!(!e.get_bool(EXTRA_PRE_APPROVAL));
        assert_eq!(e.get_char_sequence(EXTRA_PACKAGE_NAME), Some("a.b"));
    }

    #[test]
    fn pending_user_action_carries_the_confirm_intent_with_the_session() {
        let s = StatusIntent {
            status: STATUS_PENDING_USER_ACTION,
            message: None,
            package_name: None,
            session_id: 9,
            legacy_status: 0,
            other_package_name: None,
            confirm_intent: Some(rbpm::intent::Intent::new(ACTION_CONFIRM_INSTALL).with_package("rubisco.shell")),
            pre_approval: false,
        };
        let i = fill_in_intent(&s);
        let e = i.extras.as_ref().unwrap();
        assert_eq!(e.get_int(EXTRA_STATUS), -1);
        assert_eq!(e.get_int(EXTRA_SESSION_ID), 9);
        let inner: Intent = e.get_parcelable_as(EXTRA_INTENT).unwrap();
        assert_eq!(inner.action.as_deref(), Some(ACTION_CONFIRM_INSTALL));
        assert_eq!(inner.package.as_deref(), Some("rubisco.shell"));
        assert_eq!(inner.extras.as_ref().unwrap().get_int(EXTRA_SESSION_ID), 9);
    }
}
