//! `android.service.notification.StatusBarNotification` (StatusBarNotification.java: `StatusBarNotification(Parcel)`,
//! `writeToParcel`; `StatusBarNotification.aidl` is `parcelable StatusBarNotification;`).
//!
//! ```text
//!   String16 pkg, String16 opPkg, int id, int hasTag [String16 tag], int uid, int initialPid,
//!   Notification (writeToParcel directly, no marker), UserHandle (int), long postTime,
//!   int hasOverrideGroupKey [String16], int hasInstanceId [InstanceId: int]
//! ```
//!
//! `InstanceId.writeToParcel` is `writeInt(mId)` (frameworks/libs/modules-utils/.../InstanceId.java:81, fetched).
//! The key (`user|pkg|id|tag|uid`, `|overrideGroupKey` for a group summary with an override) and the group key
//! are recomputed on read, as the Java constructor does; flag `android.service.notification.notification_force_grouping`
//! is **true** in the image, so an override group key is the group key itself.

use rbabi_intent::UserHandle;
use rbbinder::{Parcel, Parcelable};

use crate::notification::Notification;
use crate::util::*;

#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarNotification {
    pub pkg: Option<String>,
    pub op_pkg: Option<String>,
    pub id: i32,
    pub tag: Option<String>,
    pub uid: i32,
    pub initial_pid: i32,
    pub notification: Notification,
    pub user: UserHandle,
    pub post_time: i64,
    pub override_group_key: Option<String>,
    pub instance_id: Option<i32>,
}

impl StatusBarNotification {
    pub fn read(p: &mut Parcel) -> AbiResult<StatusBarNotification> {
        let pkg = p.read_string16()?;
        let op_pkg = p.read_string16()?;
        let id = p.read_i32()?;
        let tag = if p.read_i32()? != 0 { p.read_string16()? } else { None };
        let uid = p.read_i32()?;
        let initial_pid = p.read_i32()?;
        let notification = Notification::read(p)?;
        let user = UserHandle::read_nullable(p)?.unwrap_or(UserHandle(UserHandle::USER_NULL));
        let post_time = p.read_i64()?;
        let override_group_key = if p.read_i32()? != 0 { p.read_string16()? } else { None };
        let instance_id = if p.read_i32()? != 0 { Some(p.read_i32()?) } else { None };
        Ok(StatusBarNotification { pkg, op_pkg, id, tag, uid, initial_pid, notification, user, post_time, override_group_key, instance_id })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_string16(self.pkg.as_deref());
        p.write_string16(self.op_pkg.as_deref());
        p.write_i32(self.id);
        match &self.tag {
            Some(t) => {
                p.write_i32(1);
                p.write_string16(Some(t));
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.uid);
        p.write_i32(self.initial_pid);
        self.notification.write(p)?;
        self.user.write_to_parcel(p);
        p.write_i64(self.post_time);
        match &self.override_group_key {
            Some(k) => {
                p.write_i32(1);
                p.write_string16(Some(k));
            }
            None => p.write_i32(0),
        }
        match self.instance_id {
            Some(i) => {
                p.write_i32(1);
                p.write_i32(i);
            }
            None => p.write_i32(0),
        }
        Ok(())
    }

    /// `StatusBarNotification.key()` (:176).
    pub fn key(&self) -> String {
        let mut k = format!(
            "{}|{}|{}|{}|{}",
            self.user.identifier(),
            self.pkg.as_deref().unwrap_or("null"),
            self.id,
            self.tag.as_deref().unwrap_or("null"),
            self.uid
        );
        if let (Some(o), true) = (&self.override_group_key, self.notification.is_group_summary()) {
            k.push('|');
            k.push_str(o);
        }
        k
    }

    /// `StatusBarNotification.groupKey()` (:190) with `notification_force_grouping` = true.
    pub fn group_key(&self) -> String {
        if let Some(o) = &self.override_group_key {
            return o.clone();
        }
        let group = self.notification.group_key.as_deref();
        let sort = self.notification.sort_key.as_deref();
        if group.is_none() && sort.is_none() {
            return self.key();
        }
        let prefix = format!("{}|{}|", self.user.identifier(), self.pkg.as_deref().unwrap_or("null"));
        match group {
            Some(g) => format!("{prefix}g:{g}"),
            None => format!("{prefix}c:{}", self.notification.channel_id.as_deref().unwrap_or("null")),
        }
    }
}
crate::impl_parcelable!(StatusBarNotification);

#[cfg(test)]
mod tests {
    use super::*;

    fn sbn() -> StatusBarNotification {
        let mut n = Notification::default();
        n.channel_id = Some("ch".into());
        n.group_key = Some("grp".into());
        n.when = 5;
        StatusBarNotification {
            pkg: Some("com.a".into()),
            op_pkg: Some("com.a".into()),
            id: 7,
            tag: Some("t".into()),
            uid: 10123,
            initial_pid: 4321,
            notification: n,
            user: UserHandle(0),
            post_time: 1_700_000_000_000,
            override_group_key: None,
            instance_id: Some(42),
        }
    }

    #[test]
    fn roundtrip_and_keys() {
        let s = sbn();
        let mut p = Parcel::new();
        s.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = StatusBarNotification::read(&mut p).unwrap();
        assert_eq!(r, s);
        assert_eq!(p.data_avail(), 0);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
        assert_eq!(r.key(), "0|com.a|7|t|10123");
        assert_eq!(r.group_key(), "0|com.a|g:grp");
        // the tail: userHandle(0), postTime, hasOverride 0, hasInstance 1 + 42
        let n = bytes.len();
        assert_eq!(&bytes[n - 8..], &[1, 0, 0, 0, 42, 0, 0, 0]);
    }

    #[test]
    fn override_group_key() {
        let mut s = sbn();
        s.override_group_key = Some("ranker_group".into());
        assert_eq!(s.group_key(), "ranker_group");
        s.notification.flags = crate::keys::FLAG_GROUP_SUMMARY;
        assert_eq!(s.key(), "0|com.a|7|t|10123|ranker_group");
        let mut s2 = sbn();
        s2.notification.group_key = None;
        s2.notification.sort_key = Some("x".into());
        assert_eq!(s2.group_key(), "0|com.a|c:ch");
    }
}
