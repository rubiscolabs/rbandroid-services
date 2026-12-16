//! Client side of `android.service.notification.INotificationListener` (Android 16: `oneway`, every call carries a
//! `long dispatchToken`), hand written because the generated proxy skips the methods that take
//! `StatusBarNotification`, `NotificationRankingUpdate`, `NotificationChannel`...: those are typed objects
//! (`int 1` + the parcelable), written with `rbabi-notif`.
//!
//! Also the `IDispatchCompletionListener` binder every connected listener gets in `onListenerConnected` (the NLS
//! reports back with `notifyDispatchComplete(token)` when `report_nls_start_and_end` is on, which it is in the image).

use rbabi_intent::UserHandle;
use rbabi_notif::channel::{NotificationChannel, NotificationChannelGroup};
use rbabi_notif::ranking::RankingUpdate;
use rbabi_notif::sbn::StatusBarNotification;
use rbabi_notif::zen::NotificationStats;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, SpIBinder, StatusT};
use rbifaces::r#gen::android::service::notification::i_notification_listener::{DESCRIPTOR, transactions as t};

pub struct ListenerProxy {
    binder: SpIBinder,
}

type R = Result<(), StatusT>;

fn bad(e: rbabi_notif::AbiError) -> StatusT {
    e.status
}

impl ListenerProxy {
    pub fn new(binder: SpIBinder) -> Self {
        ListenerProxy { binder }
    }

    fn send(&self, code: u32, fill: impl FnOnce(&mut Parcel) -> Result<(), rbabi_notif::AbiError>) -> R {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        fill(&mut d).map_err(bad)?;
        if let Some(e) = rbabi_notif::take_write_error() {
            return Err(e.status);
        }
        self.binder.transact(code, &d, FLAG_ONEWAY).map(|_| ())
    }

    /// `onListenerConnected(in NotificationRankingUpdate, in IDispatchCompletionListener, in long dispatchToken)`.
    pub fn on_listener_connected(&self, update: &RankingUpdate, completion: &SpIBinder, token: i64) -> R {
        self.send(t::ON_LISTENER_CONNECTED, |d| {
            d.write_i32(1);
            update.write(d)?;
            d.write_strong_binder(Some(completion));
            d.write_i64(token);
            Ok(())
        })
    }

    /// `onNotificationPostedFull(in StatusBarNotification, in NotificationRankingUpdate, in long)`.
    pub fn on_notification_posted_full(&self, sbn: &StatusBarNotification, update: &RankingUpdate, token: i64) -> R {
        self.send(t::ON_NOTIFICATION_POSTED_FULL, |d| {
            d.write_i32(1);
            sbn.write(d)?;
            d.write_i32(1);
            update.write(d)?;
            d.write_i64(token);
            Ok(())
        })
    }

    /// `onNotificationRemovedFull(in StatusBarNotification, in NotificationRankingUpdate, in NotificationStats, int reason, in long)`.
    pub fn on_notification_removed_full(
        &self,
        sbn: &StatusBarNotification,
        update: &RankingUpdate,
        stats: &NotificationStats,
        reason: i32,
        token: i64,
    ) -> R {
        self.send(t::ON_NOTIFICATION_REMOVED_FULL, |d| {
            d.write_i32(1);
            sbn.write(d)?;
            d.write_i32(1);
            update.write(d)?;
            d.write_i32(1);
            stats.write(d)?;
            d.write_i32(reason);
            d.write_i64(token);
            Ok(())
        })
    }

    /// `onNotificationRankingUpdate(in NotificationRankingUpdate, in long)`.
    pub fn on_notification_ranking_update(&self, update: &RankingUpdate, token: i64) -> R {
        self.send(t::ON_NOTIFICATION_RANKING_UPDATE, |d| {
            d.write_i32(1);
            update.write(d)?;
            d.write_i64(token);
            Ok(())
        })
    }

    pub fn on_listener_hints_changed(&self, hints: i32, token: i64) -> R {
        self.send(t::ON_LISTENER_HINTS_CHANGED, |d| {
            d.write_i32(hints);
            d.write_i64(token);
            Ok(())
        })
    }

    pub fn on_interruption_filter_changed(&self, filter: i32, token: i64) -> R {
        self.send(t::ON_INTERRUPTION_FILTER_CHANGED, |d| {
            d.write_i32(filter);
            d.write_i64(token);
            Ok(())
        })
    }

    pub fn on_status_bar_icons_behavior_changed(&self, hide: bool, token: i64) -> R {
        self.send(t::ON_STATUS_BAR_ICONS_BEHAVIOR_CHANGED, |d| {
            d.write_bool(hide);
            d.write_i64(token);
            Ok(())
        })
    }

    /// `onNotificationChannelModification(String pkg, in UserHandle, in NotificationChannel, int type, in long)`.
    pub fn on_notification_channel_modification(&self, pkg: &str, user_id: i32, channel: &NotificationChannel, ty: i32, token: i64) -> R {
        self.send(t::ON_NOTIFICATION_CHANNEL_MODIFICATION, |d| {
            d.write_string16(Some(pkg));
            d.write_i32(1);
            rbbinder::Parcelable::write_to_parcel(&UserHandle(user_id), d);
            d.write_i32(1);
            channel.write(d)?;
            d.write_i32(ty);
            d.write_i64(token);
            Ok(())
        })
    }

    pub fn on_notification_channel_group_modification(&self, pkg: &str, user_id: i32, group: &NotificationChannelGroup, ty: i32, token: i64) -> R {
        self.send(t::ON_NOTIFICATION_CHANNEL_GROUP_MODIFICATION, |d| {
            d.write_string16(Some(pkg));
            d.write_i32(1);
            rbbinder::Parcelable::write_to_parcel(&UserHandle(user_id), d);
            d.write_i32(1);
            group.write(d)?;
            d.write_i32(ty);
            d.write_i64(token);
            Ok(())
        })
    }
}

/// `android.service.notification.IDispatchCompletionListener` as a local service: records the completed tokens.
pub struct CompletionListener {
    pub completed: std::sync::Arc<std::sync::Mutex<Vec<i64>>>,
}

pub const COMPLETION_DESCRIPTOR: &str = "android.service.notification.IDispatchCompletionListener";

impl Remotable for CompletionListener {
    fn descriptor(&self) -> String {
        COMPLETION_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        if code != rbbinder::FIRST_CALL_TRANSACTION {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(COMPLETION_DESCRIPTOR) {
            return BAD_TYPE;
        }
        match data.read_i64() {
            Ok(tok) => {
                self.completed.lock().unwrap().push(tok);
                OK
            }
            Err(e) => e,
        }
    }
}
