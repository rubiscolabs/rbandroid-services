//! System-to-app calls on `IApplicationThread` / `IIntentReceiver` that the AIDL generator does not produce, or
//! produces with a lossy null policy. Every function returns the **request parcel** (interface token + arguments);
//! send it with `binder.transact(code, &parcel, FLAG_ONEWAY)` (both interfaces are `oneway`: no reply).
//!
//! Layouts follow the Java AIDL backend (`generate_java_binder.cpp` / `aidl_to_java.cpp`): `in` parcelables are
//! `writeTypedObject` (int32 1 + body, or 0), `in String` is String16 (null stays null, which is why the receiver
//! calls are written here: the generated proxy writes `""` for a null `String`), binders are strong binders.
//!
//! | call | code | args (IApplicationThread.aidl) |
//! |---|---|---|
//! | `scheduleReceiver` | 1 | `in Intent, in ActivityInfo, in CompatibilityInfo, int resultCode, in String data, in Bundle extras, boolean ordered, boolean assumeDelivered, int sendingUser, int processState, int sentFromUid, in String sentFromPackage` (:73-77) |
//! | `bindApplication` | 5 | see `rbabi_app::BindApplicationArgs` |
//! | `scheduleServiceArgs` | 8 | `IBinder token, in ParceledListSlice args` (:102) |
//! | `scheduleRegisteredReceiver` | 14 | `IIntentReceiver receiver, in Intent, int resultCode, in String data, in Bundle extras, boolean ordered, boolean sticky, boolean assumeDelivered, int sendingUser, int processState, int sentFromUid, in String sentFromPackage` (:113-116) |
//! | `notifyContentProviderPublishStatus` | 59 | `in ContentProviderHolder holder, String authorities, int userId, boolean published` (:177) |
//! | `IIntentReceiver.performReceive` | 1 | `in Intent, int resultCode, String data, in Bundle extras, boolean ordered, boolean sticky, int sendingUser` |
//!
//! The codes are `FIRST_CALL_TRANSACTION + index` of the declaration (no explicit ids in the file); they match the
//! tables `rbifaces` generates (`i_application_thread::transactions`).

use rbbinder::parcelable::write_typed_object;
use rbbinder::{PResult, Parcel, SpIBinder};
use rbabi_app::{ActivityInfo, BindApplicationArgs, CompatibilityInfo};
use rbabi_intent::{Bundle, Intent};

use crate::holder::ContentProviderHolder;
use crate::servicestart::{write_service_args_slice, ServiceStartArgs};

pub const APPLICATION_THREAD_DESCRIPTOR: &str = "android.app.IApplicationThread";
pub const INTENT_RECEIVER_DESCRIPTOR: &str = "android.content.IIntentReceiver";

pub const SCHEDULE_RECEIVER: u32 = 1;
pub const BIND_APPLICATION: u32 = 5;
pub const SCHEDULE_SERVICE_ARGS: u32 = 8;
pub const SCHEDULE_REGISTERED_RECEIVER: u32 = 14;
pub const NOTIFY_CONTENT_PROVIDER_PUBLISH_STATUS: u32 = 59;
pub const PERFORM_RECEIVE: u32 = 1;

/// A delivery of a broadcast (`scheduleRegisteredReceiver` / `performReceive` / `scheduleReceiver` share most fields).
#[derive(Debug, Clone)]
pub struct ReceiverCall {
    pub intent: Intent,
    pub result_code: i32,
    pub data: Option<String>,
    pub extras: Option<Bundle>,
    pub ordered: bool,
    pub sticky: bool,
    pub assume_delivered: bool,
    pub sending_user: i32,
    pub process_state: i32,
    pub sent_from_uid: i32,
    pub sent_from_package: Option<String>,
}

/// `IApplicationThread.bindApplication` (code 5).
pub fn bind_application(args: &BindApplicationArgs) -> PResult<Parcel> {
    let mut p = Parcel::new();
    args.write_transaction(&mut p)?;
    Ok(p)
}

/// `IApplicationThread.scheduleServiceArgs(token, ParceledListSlice<ServiceStartArgs>)` (code 8).
pub fn schedule_service_args(token: &SpIBinder, items: &[ServiceStartArgs]) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
    p.write_strong_binder(Some(token));
    write_service_args_slice(&mut p, items);
    p
}

/// `IApplicationThread.scheduleRegisteredReceiver` (code 14).
pub fn schedule_registered_receiver(receiver: &SpIBinder, c: &ReceiverCall) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
    p.write_strong_binder(Some(receiver));
    write_typed_object(&mut p, Some(&c.intent));
    p.write_i32(c.result_code);
    p.write_string16(c.data.as_deref());
    write_typed_object(&mut p, c.extras.as_ref());
    p.write_bool(c.ordered);
    p.write_bool(c.sticky);
    p.write_bool(c.assume_delivered);
    p.write_i32(c.sending_user);
    p.write_i32(c.process_state);
    p.write_i32(c.sent_from_uid);
    p.write_string16(c.sent_from_package.as_deref());
    p
}

/// `IApplicationThread.scheduleReceiver` (code 1): a manifest receiver.
pub fn schedule_receiver(info: &ActivityInfo, compat: &CompatibilityInfo, c: &ReceiverCall) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
    write_typed_object(&mut p, Some(&c.intent));
    write_typed_object(&mut p, Some(info));
    write_typed_object(&mut p, Some(compat));
    p.write_i32(c.result_code);
    p.write_string16(c.data.as_deref());
    write_typed_object(&mut p, c.extras.as_ref());
    p.write_bool(c.ordered);
    p.write_bool(c.assume_delivered);
    p.write_i32(c.sending_user);
    p.write_i32(c.process_state);
    p.write_i32(c.sent_from_uid);
    p.write_string16(c.sent_from_package.as_deref());
    p
}

/// `IIntentReceiver.performReceive` (code 1): delivery of a result (`resultTo`) to a receiver binder.
pub fn perform_receive(c: &ReceiverCall) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(INTENT_RECEIVER_DESCRIPTOR);
    write_typed_object(&mut p, Some(&c.intent));
    p.write_i32(c.result_code);
    p.write_string16(c.data.as_deref());
    write_typed_object(&mut p, c.extras.as_ref());
    p.write_bool(c.ordered);
    p.write_bool(c.sticky);
    p.write_i32(c.sending_user);
    p
}

/// `IApplicationThread.notifyContentProviderPublishStatus(holder, authorities, userId, published)` (code 59).
pub fn notify_content_provider_publish_status(
    holder: Option<&ContentProviderHolder>,
    authorities: &str,
    user_id: i32,
    published: bool,
) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
    write_typed_object(&mut p, holder);
    p.write_str16(authorities);
    p.write_i32(user_id);
    p.write_bool(published);
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_intent::ComponentName;
    use rbbinder::parcelable::read_typed_object;

    fn body(mut p: Parcel) -> Parcel {
        p.rewind();
        assert!(p.enforce_interface(APPLICATION_THREAD_DESCRIPTOR));
        p
    }

    fn call() -> ReceiverCall {
        let mut i = Intent::with_action("a.B");
        i.set_component(Some(ComponentName::new("p", "p.R")));
        ReceiverCall {
            intent: i,
            result_code: -1,
            data: None,
            extras: None,
            ordered: false,
            sticky: false,
            assume_delivered: true,
            sending_user: 0,
            process_state: 6,
            sent_from_uid: -1,
            sent_from_package: None,
        }
    }

    #[test]
    fn registered_receiver_keeps_null_strings_null() {
        let recv = crate::testutil::dummy_binder();
        let c = call();
        let mut p = body(schedule_registered_receiver(&recv, &c));
        assert!(p.read_strong_binder().unwrap().is_some());
        let intent: Intent = read_typed_object(&mut p).unwrap().unwrap();
        assert_eq!(intent.action.as_deref(), Some("a.B"));
        assert_eq!(p.read_i32().unwrap(), -1);
        assert_eq!(p.read_string16().unwrap(), None, "data stays null, not \"\"");
        assert_eq!(p.read_i32().unwrap(), 0, "null extras = typed-object marker 0");
        assert!(!p.read_bool().unwrap()); // ordered
        assert!(!p.read_bool().unwrap()); // sticky
        assert!(p.read_bool().unwrap()); // assumeDelivered
        assert_eq!(p.read_i32().unwrap(), 0);
        assert_eq!(p.read_i32().unwrap(), 6);
        assert_eq!(p.read_i32().unwrap(), -1);
        assert_eq!(p.read_string16().unwrap(), None);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn service_args_slice_wire() {
        let tok = crate::testutil::dummy_binder();
        let items = vec![
            ServiceStartArgs { task_removed: false, start_id: 1, flags: 0, args: Some(Intent::with_action("x")) },
            ServiceStartArgs { task_removed: true, start_id: 2, flags: 1, args: None },
        ];
        let mut p = body(schedule_service_args(&tok, &items));
        p.read_strong_binder().unwrap().unwrap();
        assert_eq!(p.read_i32().unwrap(), 1, "typed object marker of `in ParceledListSlice`");
        assert_eq!(p.read_i32().unwrap(), 2, "N");
        assert_eq!(p.read_string16().unwrap().as_deref(), Some("android.app.ServiceStartArgs"));
        assert_eq!(p.read_i32().unwrap(), 1, "element marker");
        assert!(!p.read_bool().unwrap());
        assert_eq!(p.read_i32().unwrap(), 1);
        assert_eq!(p.read_i32().unwrap(), 0);
        assert_eq!(p.read_i32().unwrap(), 1, "args != null");
        let _ = Intent::read_checked(&mut p).unwrap();
        assert_eq!(p.read_i32().unwrap(), 1, "second element marker");
        assert!(p.read_bool().unwrap());
        assert_eq!(p.read_i32().unwrap(), 2);
        assert_eq!(p.read_i32().unwrap(), 1);
        assert_eq!(p.read_i32().unwrap(), 0, "args == null");
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn publish_status_without_holder() {
        let mut p = body(notify_content_provider_publish_status(None, "a.b", 0, false));
        assert_eq!(p.read_i32().unwrap(), 0);
        assert_eq!(p.read_string16().unwrap().as_deref(), Some("a.b"));
        assert_eq!(p.read_i32().unwrap(), 0);
        assert!(!p.read_bool().unwrap());
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn perform_receive_layout() {
        let c = call();
        let mut p = perform_receive(&c);
        p.rewind();
        assert!(p.enforce_interface(INTENT_RECEIVER_DESCRIPTOR));
        let _: Intent = read_typed_object(&mut p).unwrap().unwrap();
        assert_eq!(p.read_i32().unwrap(), -1);
        assert_eq!(p.read_string16().unwrap(), None);
        assert_eq!(p.read_i32().unwrap(), 0);
        assert!(!p.read_bool().unwrap());
        assert!(!p.read_bool().unwrap());
        assert_eq!(p.read_i32().unwrap(), 0);
        assert_eq!(p.data_avail(), 0);
    }
}
