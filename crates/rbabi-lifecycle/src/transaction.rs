//! `android.app.servertransaction.ClientTransaction` and the `IApplicationThread.scheduleTransaction`
//! request that carries it.
//!
//! Android 16 changed the transaction: it is now **one list of items**
//! (`mTransactionItems`), lifecycle items included, and the wire form is
//! `writeParcelableList(mTransactionItems, flags)` (`ClientTransaction.java:257`):
//!
//! ```text
//! int32 N                                   (-1 would be a null list; the server never sends it)
//! N x { String16 class name, item body }    (Parcel.writeParcelable)
//! ```
//!
//! The pre-Android-14 `callbacks` + `lifecycleStateRequest` + `activityToken` triple is gone from
//! the wire (it remains only as `@UnsupportedAppUsage` fields the client rebuilds from the list on
//! read, `ClientTransaction.java:272-285`: the first lifecycle item is the "lifecycle state
//! request", the other items are the "callbacks").
//!
//! `IApplicationThread.scheduleTransaction(in ClientTransaction transaction)` is transaction code
//! 55 (`FIRST_CALL_TRANSACTION + 54`) of the `oneway` interface `android.app.IApplicationThread`:
//! interface token, then the parcelable as a typed object (`int32 1` + the list above).

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder, FIRST_CALL_TRANSACTION, FLAG_ONEWAY};

use crate::items::ClientTransactionItem;
use crate::util::BinderRef;

/// `android.app.IApplicationThread`.
pub const APPLICATION_THREAD_DESCRIPTOR: &str = "android.app.IApplicationThread";
/// Transaction code of `IApplicationThread.scheduleTransaction` (the 55th method of the AIDL file).
pub const SCHEDULE_TRANSACTION: u32 = FIRST_CALL_TRANSACTION + 54;

/// A sequence of items for one app.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClientTransaction {
    pub items: Vec<ClientTransactionItem>,
}

impl ClientTransaction {
    pub fn new() -> Self {
        Self::default()
    }

    /// `addTransactionItem`.
    pub fn add(&mut self, item: ClientTransactionItem) -> &mut Self {
        self.items.push(item);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// `getLifecycleStateRequest()`: the first lifecycle item (`setLifecycleStateRequest` keeps the first).
    pub fn lifecycle_state_request(&self) -> Option<&ClientTransactionItem> {
        self.items.iter().find(|i| i.is_activity_lifecycle_item())
    }

    /// `getCallbacks()`: the items that are not lifecycle items.
    pub fn callbacks(&self) -> Vec<&ClientTransactionItem> {
        self.items.iter().filter(|i| !i.is_activity_lifecycle_item()).collect()
    }

    /// The deprecated `getActivityToken()`: the activity of the first item that has one.
    pub fn activity_token(&self) -> Option<&BinderRef> {
        self.items.iter().find_map(|i| i.activity_token())
    }
}

impl Parcelable for ClientTransaction {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.items.len() as i32);
        for it in &self.items {
            p.write_string16(Some(it.class_name()));
            it.write_body(p);
        }
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let n = p.read_i32()?;
        if n < 0 {
            return Ok(ClientTransaction::default());
        }
        let n = rbabi_app::util::check_count(p, n, 4)?;
        let mut items = Vec::with_capacity(n.min(16));
        for _ in 0..n {
            let class = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
            items.push(ClientTransactionItem::read_body(&class, p)?);
        }
        Ok(ClientTransaction { items })
    }
}

/// The request parcel of `scheduleTransaction(tx)`: interface token + typed object.
pub fn schedule_transaction_request(tx: &ClientTransaction) -> Parcel {
    let mut d = Parcel::new();
    d.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
    d.write_i32(1);
    tx.write_to_parcel(&mut d);
    d
}

/// Server side of a fake app: reads a `scheduleTransaction` request (after the transaction code
/// was matched). The interface token is checked.
pub fn read_schedule_transaction(data: &mut Parcel) -> PResult<ClientTransaction> {
    if !data.enforce_interface(APPLICATION_THREAD_DESCRIPTOR) {
        return Err(BAD_TYPE);
    }
    if data.read_i32()? == 0 {
        return Err(UNEXPECTED_NULL);
    }
    ClientTransaction::read_from_parcel(data)
}

/// `IApplicationThread.scheduleEnterAnimationComplete(IBinder token)` (oneway, transaction 45 of the generated interface):
/// the activity's enter animation is over (`Activity.onEnterAnimationComplete`).
pub const SCHEDULE_ENTER_ANIMATION_COMPLETE: u32 = FIRST_CALL_TRANSACTION + 44;

/// The request parcel of `scheduleEnterAnimationComplete(token)`.
pub fn schedule_enter_animation_complete_request(token: &SpIBinder) -> Parcel {
    let mut d = Parcel::new();
    d.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
    d.write_strong_binder(Some(token));
    d
}

/// `IApplicationThread.scheduleEnterAnimationComplete` over `thread`: a oneway call.
pub fn schedule_enter_animation_complete(thread: &SpIBinder, token: &SpIBinder) -> std::result::Result<(), StatusT> {
    let d = schedule_enter_animation_complete_request(token);
    thread.transact(SCHEDULE_ENTER_ANIMATION_COMPLETE, &d, FLAG_ONEWAY).map(|_| ())
}

/// `IApplicationThread.scheduleTransaction` over `thread`: a oneway call.
pub fn schedule_transaction(thread: &SpIBinder, tx: &ClientTransaction) -> std::result::Result<(), StatusT> {
    let d = schedule_transaction_request(tx);
    thread.transact(SCHEDULE_TRANSACTION, &d, FLAG_ONEWAY).map(|_| ())
}

#[cfg(test)]
mod enter_animation_tests {
    use super::*;

    #[test]
    fn enter_animation_complete_is_transaction_45_with_the_activity_token() {
        // IApplicationThread.aidl: scheduleEnterAnimationComplete is the 45th method (rbifaces' generated table says code 45)
        assert_eq!(SCHEDULE_ENTER_ANIMATION_COMPLETE, 45);
        assert_eq!(SCHEDULE_TRANSACTION, 55);
        let token = SpIBinder::Local(std::sync::Arc::new(Dummy) as std::sync::Arc<dyn rbbinder::Remotable>);
        let mut p = schedule_enter_animation_complete_request(&token);
        p.rewind();
        assert!(p.enforce_interface(APPLICATION_THREAD_DESCRIPTOR));
        assert!(p.read_strong_binder().unwrap().is_some());
        assert_eq!(p.data_avail(), 0, "nothing else in the request");
    }

    struct Dummy;
    impl rbbinder::Remotable for Dummy {
        fn descriptor(&self) -> String {
            "android.os.Binder".into()
        }
        fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
            0
        }
    }
}
