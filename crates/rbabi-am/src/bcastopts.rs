//! `android.app.BroadcastOptions` as it travels: a `Bundle` (`BroadcastOptions.toBundle()`,
//! `core/java/android/app/BroadcastOptions.java:1177-1250`; reader constructor `:344-375`). The
//! `options` argument of `broadcastIntentWithFeature` is that bundle (null when the sender set none).
//!
//! Keys (all `android:broadcast.*`, `:127-246`) and the rule that a key is only written when its value is
//! not the default (so absent = default):
//!
//! | key suffix | type | default | written when |
//! |---|---|---|---|
//! | `flags` | int | 0 | `!= 0` (`FLAG_DONT_SEND_TO_RESTRICTED_APPS` 1, `ALLOW_BACKGROUND_ACTIVITY_STARTS` 2, `REQUIRE_COMPAT_CHANGE_ENABLED` 4, `IS_ALARM_BROADCAST` 8, `SHARE_IDENTITY` 16, `INTERACTIVE` 32, `DEBUG_LOG` 64) |
//! | `temporaryAppAllowlistDuration` (long), `...Type` (int), `...ReasonCode` (int, default `REASON_UNKNOWN` 0), `...Reason` (String) | | unset | `duration > 0 && type != NONE(-1)` (`isTemporaryAppAllowlistSet` `:437`) |
//! | `minManifestReceiverApiLevel` | int | 0 | `!= 0` |
//! | `maxManifestReceiverApiLevel` | int | `CUR_DEVELOPMENT` (10000) | `!= CUR_DEVELOPMENT` |
//! | `requireAllOfPermissions`, `requireNoneOfPermissions` | String[] | null | non-null |
//! | `requireCompatChangeId` | long | `CHANGE_INVALID` (`Long.MIN_VALUE`) | `!= CHANGE_INVALID` |
//! | `idForResponseEvent` | long | 0 | `!= 0` |
//! | `deliveryGroupPolicy` | int | `DELIVERY_GROUP_POLICY_ALL` 0 (`MOST_RECENT` 1, `MERGED` 2) | `!= ALL` |
//! | `deliveryGroupMatchingNamespace`, `deliveryGroupMatchingKey` | String | null | non-null |
//! | `deliveryGroupExtrasMerger` (Parcelable `BundleMerger`), `deliveryGroupMatchingFilter` (`IntentFilter`) | | | only kept as present/absent here |
//! | `deferralPolicy` | int | `DEFERRAL_POLICY_DEFAULT` 0 (`NONE` 1, `UNTIL_ACTIVE` 2) | `!= DEFAULT` |
//! | `includedPackageNames` | String[] | null | non-empty |
//! | `debugReason` | String | null | non-null |
//!
//! `ComponentOptions` (the superclass) adds its own keys (background activity start mode, ...); they are
//! ignored here. There is no aconfig-gated branch in `toBundle`/the reader.

use rbabi_intent::{Bundle, Value};

pub const KEY_FLAGS: &str = "android:broadcast.flags";
pub const KEY_TEMPORARY_APP_ALLOWLIST_DURATION: &str = "android:broadcast.temporaryAppAllowlistDuration";
pub const KEY_TEMPORARY_APP_ALLOWLIST_TYPE: &str = "android:broadcast.temporaryAppAllowlistType";
pub const KEY_TEMPORARY_APP_ALLOWLIST_REASON_CODE: &str = "android:broadcast.temporaryAppAllowlistReasonCode";
pub const KEY_TEMPORARY_APP_ALLOWLIST_REASON: &str = "android:broadcast.temporaryAppAllowlistReason";
pub const KEY_MIN_MANIFEST_RECEIVER_API_LEVEL: &str = "android:broadcast.minManifestReceiverApiLevel";
pub const KEY_MAX_MANIFEST_RECEIVER_API_LEVEL: &str = "android:broadcast.maxManifestReceiverApiLevel";
pub const KEY_REQUIRE_ALL_OF_PERMISSIONS: &str = "android:broadcast.requireAllOfPermissions";
pub const KEY_REQUIRE_NONE_OF_PERMISSIONS: &str = "android:broadcast.requireNoneOfPermissions";
pub const KEY_REQUIRE_COMPAT_CHANGE_ID: &str = "android:broadcast.requireCompatChangeId";
pub const KEY_ID_FOR_RESPONSE_EVENT: &str = "android:broadcast.idForResponseEvent";
pub const KEY_DELIVERY_GROUP_POLICY: &str = "android:broadcast.deliveryGroupPolicy";
pub const KEY_DELIVERY_GROUP_NAMESPACE: &str = "android:broadcast.deliveryGroupMatchingNamespace";
pub const KEY_DELIVERY_GROUP_KEY: &str = "android:broadcast.deliveryGroupMatchingKey";
pub const KEY_DELIVERY_GROUP_EXTRAS_MERGER: &str = "android:broadcast.deliveryGroupExtrasMerger";
pub const KEY_DELIVERY_GROUP_MATCHING_FILTER: &str = "android:broadcast.deliveryGroupMatchingFilter";
pub const KEY_DEFERRAL_POLICY: &str = "android:broadcast.deferralPolicy";
pub const KEY_INCLUDED_PACKAGES: &str = "android:broadcast.includedPackageNames";
pub const KEY_DEBUG_REASON: &str = "android:broadcast.debugReason";

pub const FLAG_DONT_SEND_TO_RESTRICTED_APPS: i32 = 1 << 0;
pub const FLAG_ALLOW_BACKGROUND_ACTIVITY_STARTS: i32 = 1 << 1;
pub const FLAG_REQUIRE_COMPAT_CHANGE_ENABLED: i32 = 1 << 2;
pub const FLAG_IS_ALARM_BROADCAST: i32 = 1 << 3;
pub const FLAG_SHARE_IDENTITY: i32 = 1 << 4;
pub const FLAG_INTERACTIVE: i32 = 1 << 5;
pub const FLAG_DEBUG_LOG: i32 = 1 << 6;

/// `Build.VERSION_CODES.CUR_DEVELOPMENT`.
pub const CUR_DEVELOPMENT: i32 = 10_000;
/// `BroadcastOptions.CHANGE_INVALID`.
pub const CHANGE_INVALID: i64 = i64::MIN;
/// `PowerExemptionManager.TEMPORARY_ALLOW_LIST_TYPE_NONE`.
pub const TEMPORARY_ALLOW_LIST_TYPE_NONE: i32 = -1;

/// The decoded options.
#[derive(Debug, Clone, PartialEq)]
pub struct BroadcastOptionsBundle {
    pub flags: i32,
    /// `None` when no temporary allowlist was set.
    pub temporary_allowlist: Option<TemporaryAllowlist>,
    pub min_manifest_receiver_api_level: i32,
    pub max_manifest_receiver_api_level: i32,
    pub require_all_of_permissions: Option<Vec<String>>,
    pub require_none_of_permissions: Option<Vec<String>>,
    pub require_compat_change_id: i64,
    pub id_for_response_event: i64,
    pub delivery_group_policy: i32,
    pub delivery_group_namespace: Option<String>,
    pub delivery_group_key: Option<String>,
    pub has_extras_merger: bool,
    pub has_matching_filter: bool,
    pub deferral_policy: i32,
    pub included_packages: Option<Vec<String>>,
    pub debug_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TemporaryAllowlist {
    pub duration_ms: i64,
    pub ty: i32,
    pub reason_code: i32,
    pub reason: Option<String>,
}

impl Default for BroadcastOptionsBundle {
    fn default() -> Self {
        BroadcastOptionsBundle {
            flags: 0,
            temporary_allowlist: None,
            min_manifest_receiver_api_level: 0,
            max_manifest_receiver_api_level: CUR_DEVELOPMENT,
            require_all_of_permissions: None,
            require_none_of_permissions: None,
            require_compat_change_id: CHANGE_INVALID,
            id_for_response_event: 0,
            delivery_group_policy: 0,
            delivery_group_namespace: None,
            delivery_group_key: None,
            has_extras_merger: false,
            has_matching_filter: false,
            deferral_policy: 0,
            included_packages: None,
            debug_reason: None,
        }
    }
}

fn str_array(b: &Bundle, key: &str) -> Option<Vec<String>> {
    match b.get(key)? {
        Value::StringArray(v) => Some(v.iter().map(|s| s.clone().unwrap_or_default()).collect()),
        _ => None,
    }
}

fn string(b: &Bundle, key: &str) -> Option<String> {
    match b.get(key)? {
        Value::String(s) | Value::CharSequence(s) => Some(s.clone()),
        _ => None,
    }
}

impl BroadcastOptionsBundle {
    pub fn is_flag_set(&self, f: i32) -> bool {
        self.flags & f != 0
    }

    /// `new BroadcastOptions(Bundle)` (`:344`).
    pub fn from_bundle(b: &Bundle) -> Self {
        let temporary_allowlist = if b.contains_key(KEY_TEMPORARY_APP_ALLOWLIST_DURATION) {
            Some(TemporaryAllowlist {
                duration_ms: b.get_long(KEY_TEMPORARY_APP_ALLOWLIST_DURATION),
                ty: b.get_int(KEY_TEMPORARY_APP_ALLOWLIST_TYPE),
                reason_code: b.get_int_or(KEY_TEMPORARY_APP_ALLOWLIST_REASON_CODE, 0),
                reason: string(b, KEY_TEMPORARY_APP_ALLOWLIST_REASON),
            })
        } else {
            None
        };
        BroadcastOptionsBundle {
            flags: b.get_int_or(KEY_FLAGS, 0),
            temporary_allowlist,
            min_manifest_receiver_api_level: b.get_int_or(KEY_MIN_MANIFEST_RECEIVER_API_LEVEL, 0),
            max_manifest_receiver_api_level: b.get_int_or(KEY_MAX_MANIFEST_RECEIVER_API_LEVEL, CUR_DEVELOPMENT),
            require_all_of_permissions: str_array(b, KEY_REQUIRE_ALL_OF_PERMISSIONS),
            require_none_of_permissions: str_array(b, KEY_REQUIRE_NONE_OF_PERMISSIONS),
            require_compat_change_id: match b.get(KEY_REQUIRE_COMPAT_CHANGE_ID) {
                Some(Value::Long(l)) => *l,
                _ => CHANGE_INVALID,
            },
            id_for_response_event: b.get_long(KEY_ID_FOR_RESPONSE_EVENT),
            delivery_group_policy: b.get_int_or(KEY_DELIVERY_GROUP_POLICY, 0),
            delivery_group_namespace: string(b, KEY_DELIVERY_GROUP_NAMESPACE),
            delivery_group_key: string(b, KEY_DELIVERY_GROUP_KEY),
            has_extras_merger: b.contains_key(KEY_DELIVERY_GROUP_EXTRAS_MERGER),
            has_matching_filter: b.contains_key(KEY_DELIVERY_GROUP_MATCHING_FILTER),
            deferral_policy: b.get_int_or(KEY_DEFERRAL_POLICY, 0),
            included_packages: str_array(b, KEY_INCLUDED_PACKAGES),
            debug_reason: string(b, KEY_DEBUG_REASON),
        }
    }

    /// `toBundle()` (`:1177`): only non-default values are written. The two parcelable keys
    /// (`BundleMerger`, `IntentFilter`) cannot be rebuilt from presence flags and are not written.
    pub fn to_bundle(&self) -> Bundle {
        let mut b = Bundle::new();
        if self.flags != 0 {
            b.put(KEY_FLAGS, Value::Int(self.flags));
        }
        if let Some(t) = &self.temporary_allowlist {
            if t.duration_ms > 0 && t.ty != TEMPORARY_ALLOW_LIST_TYPE_NONE {
                b.put(KEY_TEMPORARY_APP_ALLOWLIST_DURATION, Value::Long(t.duration_ms));
                b.put(KEY_TEMPORARY_APP_ALLOWLIST_TYPE, Value::Int(t.ty));
                b.put(KEY_TEMPORARY_APP_ALLOWLIST_REASON_CODE, Value::Int(t.reason_code));
                b.put(
                    KEY_TEMPORARY_APP_ALLOWLIST_REASON,
                    t.reason.clone().map(Value::String).unwrap_or(Value::Null),
                );
            }
        }
        if self.min_manifest_receiver_api_level != 0 {
            b.put(KEY_MIN_MANIFEST_RECEIVER_API_LEVEL, Value::Int(self.min_manifest_receiver_api_level));
        }
        if self.max_manifest_receiver_api_level != CUR_DEVELOPMENT {
            b.put(KEY_MAX_MANIFEST_RECEIVER_API_LEVEL, Value::Int(self.max_manifest_receiver_api_level));
        }
        let arr = |v: &Vec<String>| Value::StringArray(v.iter().cloned().map(Some).collect());
        if let Some(v) = &self.require_all_of_permissions {
            b.put(KEY_REQUIRE_ALL_OF_PERMISSIONS, arr(v));
        }
        if let Some(v) = &self.require_none_of_permissions {
            b.put(KEY_REQUIRE_NONE_OF_PERMISSIONS, arr(v));
        }
        if self.require_compat_change_id != CHANGE_INVALID {
            b.put(KEY_REQUIRE_COMPAT_CHANGE_ID, Value::Long(self.require_compat_change_id));
        }
        if self.id_for_response_event != 0 {
            b.put(KEY_ID_FOR_RESPONSE_EVENT, Value::Long(self.id_for_response_event));
        }
        if self.delivery_group_policy != 0 {
            b.put(KEY_DELIVERY_GROUP_POLICY, Value::Int(self.delivery_group_policy));
        }
        if let Some(s) = &self.delivery_group_namespace {
            b.put(KEY_DELIVERY_GROUP_NAMESPACE, Value::String(s.clone()));
        }
        if let Some(s) = &self.delivery_group_key {
            b.put(KEY_DELIVERY_GROUP_KEY, Value::String(s.clone()));
        }
        if self.deferral_policy != 0 {
            b.put(KEY_DEFERRAL_POLICY, Value::Int(self.deferral_policy));
        }
        if let Some(v) = &self.included_packages {
            if !v.is_empty() {
                b.put(KEY_INCLUDED_PACKAGES, arr(v));
            }
        }
        if let Some(s) = &self.debug_reason {
            b.put(KEY_DEBUG_REASON, Value::String(s.clone()));
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bundle_is_all_defaults() {
        assert_eq!(BroadcastOptionsBundle::from_bundle(&Bundle::new()), BroadcastOptionsBundle::default());
        assert!(BroadcastOptionsBundle::default().to_bundle().is_empty());
    }

    #[test]
    fn round_trip_every_key() {
        let o = BroadcastOptionsBundle {
            flags: FLAG_SHARE_IDENTITY | FLAG_INTERACTIVE,
            temporary_allowlist: Some(TemporaryAllowlist { duration_ms: 10_000, ty: 0, reason_code: 305, reason: Some("alarm".into()) }),
            min_manifest_receiver_api_level: 26,
            max_manifest_receiver_api_level: 33,
            require_all_of_permissions: Some(vec!["a.B".into(), "c.D".into()]),
            require_none_of_permissions: Some(vec!["e.F".into()]),
            require_compat_change_id: 123,
            id_for_response_event: 77,
            delivery_group_policy: 1,
            delivery_group_namespace: Some("ns".into()),
            delivery_group_key: Some("k".into()),
            has_extras_merger: false,
            has_matching_filter: false,
            deferral_policy: 2,
            included_packages: Some(vec!["p.q".into()]),
            debug_reason: Some("why".into()),
        };
        let b = o.to_bundle();
        assert_eq!(BroadcastOptionsBundle::from_bundle(&b), o);
        // and through the wire
        let mut p = rbbinder::Parcel::new();
        Bundle::write_nullable(&mut p, Some(&b));
        p.rewind();
        let back = Bundle::read_nullable(&mut p).unwrap().unwrap();
        assert_eq!(BroadcastOptionsBundle::from_bundle(&back), o);
    }

    #[test]
    fn allowlist_needs_positive_duration_and_a_type() {
        let mut o = BroadcastOptionsBundle::default();
        o.temporary_allowlist = Some(TemporaryAllowlist { duration_ms: 0, ty: 0, reason_code: 0, reason: None });
        assert!(o.to_bundle().is_empty());
        o.temporary_allowlist = Some(TemporaryAllowlist { duration_ms: 5, ty: -1, reason_code: 0, reason: None });
        assert!(o.to_bundle().is_empty());
    }

    #[test]
    fn key_names_golden() {
        // BroadcastOptions.java:127..246
        assert_eq!(KEY_FLAGS, "android:broadcast.flags");
        assert_eq!(KEY_INCLUDED_PACKAGES, "android:broadcast.includedPackageNames");
        assert_eq!(KEY_DELIVERY_GROUP_KEY, "android:broadcast.deliveryGroupMatchingKey");
        let mut b = Bundle::new();
        b.put(KEY_FLAGS, Value::Int(FLAG_IS_ALARM_BROADCAST));
        let o = BroadcastOptionsBundle::from_bundle(&b);
        assert!(o.is_flag_set(FLAG_IS_ALARM_BROADCAST) && !o.is_flag_set(FLAG_SHARE_IDENTITY));
    }
}
