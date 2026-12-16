//! Golden byte tests: the bytes the Java `writeToParcel` / AIDL backend of Android 16 QPR2 produces, derived by an
//! independent implementation (`golden_gen.py`, one function per Java method, file:line cited there and in the source of
//! each type) and compared byte for byte with what this crate writes, and read back.

use rbabi_app::PackageItemInfo;
use rbabi_intent::ParceledListSlice;
use rbabi_perm::appops::{key_flags, key_uid_state, make_key};
use rbabi_perm::*;
use rbbinder::{Parcel, Parcelable};

#[path = "golden/vectors.rs"]
mod vectors;
use vectors::*;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn bytes_of<T: Parcelable>(v: &T) -> String {
    let mut p = Parcel::new();
    v.write_to_parcel(&mut p);
    hex(p.data())
}

/// Writes, compares with the golden, reads the golden back and compares the value and that the parcel is consumed.
fn check<T: Parcelable + std::fmt::Debug + PartialEq>(v: &T, golden: &str) {
    assert_eq!(bytes_of(v), golden, "write of {v:?}");
    let raw: Vec<u8> = (0..golden.len()).step_by(2).map(|i| u8::from_str_radix(&golden[i..i + 2], 16).unwrap()).collect();
    let mut p = Parcel::from_bytes(raw);
    let back = T::read_from_parcel(&mut p).expect("read golden");
    assert_eq!(&back, v);
    assert_eq!(p.data_avail(), 0, "reader consumed everything");
}

fn item(name: &str, pkg: &str) -> PackageItemInfo {
    PackageItemInfo {
        name: Some(name.into()),
        package_name: Some(pkg.into()),
        show_user_icon: -10000,
        ..Default::default()
    }
}

#[test]
fn permission_info() {
    let mut it = item("com.x.PERM", "com.x");
    it.label_res = 0x7f010001;
    it.non_localized_label = Some("Perm".into());
    let v = PermissionInfo {
        item: it,
        protection_level: 1,
        flags: 4,
        group: Some("android.permission-group.CAMERA".into()),
        description_res: 0x7f010002,
        known_certs: Some(vec!["AB".into(), "CD".into()]),
        ..Default::default()
    };
    check(&v, PERMISSION_INFO);
}

#[test]
fn permission_info_with_valid_purposes_bundle() {
    let v = PermissionInfo {
        item: item("p.Q", "p"),
        protection_level: 0x1002,
        background_permission: Some("p.BG".into()),
        request_res: 7,
        non_localized_description: Some("desc".into()),
        known_certs: None,
        requires_purpose: true,
        requires_purpose_target_sdk_version: 36,
        valid_purposes: vec![("pur".into(), ValidPurposeInfo { name: "pur".into(), max_target_sdk_version: 34 })],
        ..Default::default()
    };
    check(&v, PERMISSION_INFO_PURPOSES);
}

#[test]
fn permission_group_info() {
    let mut it = item("android.permission-group.CAMERA", "android");
    it.label_res = 0x1040001;
    it.icon = 0x10800a1;
    let v = PermissionGroupInfo {
        item: it,
        description_res: 0x1040002,
        request_res: 0x1040003,
        request_detail_resource_id: 0x1040004,
        background_request_resource_id: 0x1040005,
        background_request_detail_resource_id: 0x1040006,
        non_localized_description: None,
        flags: 1,
        priority: 100,
    };
    check(&v, PERMISSION_GROUP_INFO);
}

#[test]
fn split_permission_state_and_presentation() {
    check(
        &SplitPermissionInfoParcelable {
            split_permission: "android.permission.ACCESS_COARSE_LOCATION".into(),
            new_permissions: vec!["android.permission.ACCESS_BACKGROUND_LOCATION".into()],
            target_sdk: 29,
        },
        SPLIT_PERMISSION,
    );
    check(&PermissionState { granted: true, flags: 0x4010 }, PERMISSION_STATE);
    check(
        &RuntimePermissionPresentationInfo { label: "Camera".into(), granted: true, standard: false },
        RUNTIME_PRESENTATION,
    );
}

fn simple_source() -> AttributionSourceState {
    AttributionSourceState {
        uid: 10123,
        package_name: Some("com.x".into()),
        next: Some(vec![]),
        ..Default::default()
    }
}

#[test]
fn attribution_source_state() {
    check(&simple_source(), ATTRIBUTION_SIMPLE);
    let tail = AttributionSourceState {
        pid: 4242,
        uid: 10200,
        package_name: Some("com.y".into()),
        attribution_tag: Some("tag".into()),
        renounced_permissions: Some(vec![Some("android.permission.CAMERA".into())]),
        next: Some(vec![]),
        ..Default::default()
    };
    let head = AttributionSourceState {
        pid: 4141,
        uid: 10123,
        package_name: Some("com.x".into()),
        attribution_tag: Some("feat".into()),
        next: Some(vec![tail]),
        ..Default::default()
    };
    check(&head, ATTRIBUTION_CHAIN);
    assert_eq!(head.chain_len(), 2);
    // the AIDL defaults: everything null, `next` null
    check(&AttributionSourceState::default(), ATTRIBUTION_NULL_NEXT);
}

#[test]
fn attribution_source_state_is_a_structured_parcelable_a_reader_may_extend() {
    // a newer writer appends a field: the reader stops at the size word and skips it
    let mut p = Parcel::new();
    let start = p.begin_parcelable();
    p.write_i32(7); // pid
    p.write_i32(10001); // uid
    p.write_i32(3); // deviceId
    p.write_string16(Some("a.b"));
    p.write_string16(None);
    p.write_strong_binder(None);
    p.write_string_array(None);
    p.write_i32(-1); // next
    p.write_i32(0x1234_5678); // a field this version does not know
    p.end_parcelable(start);
    p.write_i32(99); // what follows the parcelable
    p.rewind();
    let s = AttributionSourceState::read_from_parcel(&mut p).unwrap();
    assert_eq!((s.pid, s.uid, s.device_id, s.package_name.as_deref(), s.next), (7, 10001, 3, Some("a.b"), None));
    assert_eq!(p.read_i32().unwrap(), 99);
    // an older writer stops early: the rest keeps the defaults
    let mut p = Parcel::new();
    let start = p.begin_parcelable();
    p.write_i32(5);
    p.end_parcelable(start);
    p.rewind();
    let s = AttributionSourceState::read_from_parcel(&mut p).unwrap();
    assert_eq!((s.pid, s.uid, s.package_name), (5, -1, None));
    // a size below 4 is a BadParcelableException
    let mut p = Parcel::new();
    p.write_i32(3);
    p.rewind();
    assert!(AttributionSourceState::read_from_parcel(&mut p).is_err());
}

#[test]
fn attribution_source_checks_the_caller_like_java() {
    let mut s = AttributionSource::new(10123, 4141, Some("com.x"), None, None);
    assert!(s.check_calling_uid(10123));
    assert!(s.check_calling_uid(0)); // root
    assert!(s.check_calling_uid(1000)); // system
    assert!(s.check_calling_uid(101000)); // system app id of another user
    assert!(!s.check_calling_uid(10124));
    assert!(s.check_calling_pid(4141));
    assert!(!s.check_calling_pid(4142));
    assert_eq!(s.enforce_unparceled(10124, 4141).unwrap_err(), "Calling uid: 10124 doesn't match source uid: 10123");
    assert_eq!(s.enforce_unparceled(10123, 4142).unwrap_err(), "Calling pid: 4142 doesn't match source pid: 4141");
    // oneway: the pid is invalidated, then the check passes
    let mut oneway = AttributionSource::new(10123, 4141, Some("com.x"), None, None);
    oneway.enforce_unparceled(10123, 0).unwrap();
    assert_eq!(oneway.0.pid, -1);
    s.enforce_unparceled(10123, 4141).unwrap();
    // an unset pid is accepted from any caller pid
    let mut unset = AttributionSource::new(10123, -1, Some("com.x"), None, None);
    unset.enforce_unparceled(10123, 31337).unwrap();
}

#[test]
fn attribution_source_equality_ignores_only_the_outer_token() {
    let a = simple_source();
    let mut b = simple_source();
    b.pid = 99; // pid is not compared
    assert!(a.equals_except_token(&b));
    b.attribution_tag = Some("t".into());
    assert!(!a.equals_except_token(&b));
    // renounced permissions: null and empty differ (Arrays.equals)
    let mut c = simple_source();
    c.renounced_permissions = Some(vec![]);
    assert!(!a.equals_except_token(&c));
    // next: absent (null or empty array) is the same, present differs
    let mut d = simple_source();
    d.next = None;
    assert!(a.equals_except_token(&d));
    let e = simple_source().with_next(simple_source());
    assert!(!a.equals_except_token(&e));
}

#[test]
fn appops_event_types() {
    let px = OpEventProxyInfo::new(10200, Some("com.y"), None);
    check(&px, PROXY_INFO);
    check(&NoteOpEvent { note_time: 1_700_000_000_000, duration: -1, proxy: Some(px.clone()) }, NOTE_OP_EVENT);
    check(&NoteOpEvent { note_time: 5, duration: 250, proxy: None }, NOTE_OP_EVENT_PLAIN);
}

#[test]
fn appops_op_entries() {
    let px = OpEventProxyInfo::new(10200, Some("com.y"), None);
    let acc = vec![
        // written in ascending key order whatever the order of the model
        (make_key(600, 1), NoteOpEvent { note_time: 5, duration: 250, proxy: None }),
        (make_key(200, 1), NoteOpEvent { note_time: 1_700_000_000_000, duration: -1, proxy: Some(px) }),
    ];
    let e = AttributedOpEntry { op: 26, running: true, access_events: Some(acc), reject_events: Some(vec![]) };
    // reading gives them back sorted (a LongSparseArray)
    let mut p = Parcel::new();
    e.write_to_parcel(&mut p);
    assert_eq!(hex(p.data()), ATTRIBUTED_OP_ENTRY);
    p.rewind();
    let back = AttributedOpEntry::read_from_parcel(&mut p).unwrap();
    let mut want = e.clone();
    want.access_events.as_mut().unwrap().sort_by_key(|x| x.0);
    assert_eq!(back, want);

    let entry = OpEntry {
        op: 26,
        mode: 0,
        attributed: vec![
            (Some("feature".into()), AttributedOpEntry { op: 26, running: false, access_events: None, reject_events: None }),
            (None, AttributedOpEntry { op: 26, running: true, access_events: Some(vec![]), reject_events: None }),
        ],
    };
    check(&entry, OP_ENTRY);
    check(
        &PackageOps {
            package_name: "com.x".into(),
            uid: 10123,
            ops: vec![OpEntry { op: 27, mode: 3, attributed: vec![] }],
        },
        PACKAGE_OPS,
    );
}

#[test]
fn appops_keys() {
    let k = make_key(200, 0x11);
    assert_eq!(k, (200i64 << 31) | 0x11);
    assert_eq!((key_uid_state(k), key_flags(k)), (200, 0x11));
}

#[test]
fn noted_ops_and_small_types() {
    check(
        &SyncNotedAppOp {
            op_mode: 0,
            op_code: 26,
            attribution_tag: Some("feat".into()),
            package_name: Some("com.x".into()),
        },
        SYNC_NOTED_FULL,
    );
    check(&SyncNotedAppOp { op_mode: 1, op_code: 0, attribution_tag: None, package_name: None }, SYNC_NOTED_BARE);
    check(
        &AsyncNotedAppOp {
            op_code: 27,
            noting_uid: 10123,
            attribution_tag: None,
            message: "camera opened".into(),
            time: 1_700_000_000_000,
        },
        ASYNC_NOTED,
    );
    check(
        &MessageSamplingConfig { sampled_op_code: -1, acceptable_left_distance: 0, expiration_time_since_boot_millis: 3_600_000 },
        SAMPLING,
    );
    check(
        &RuntimeAppOpAccessMessage {
            uid: 10123,
            op_code: 26,
            package_name: "com.x".into(),
            attribution_tag: Some("feat".into()),
            message: "stack".into(),
            sampling_strategy: 2,
        },
        RUNTIME_MESSAGE,
    );
}

#[test]
fn package_tags_list_is_written_in_arraymap_order() {
    // input order is the reverse of the hash order; null tag (hash 0) sorts first in its ArraySet
    let v = PackageTagsList {
        packages: vec![
            ("com.b".into(), vec![Some("t1".into()), None]),
            ("com.a".into(), vec![]),
        ],
    };
    let mut p = Parcel::new();
    v.write_to_parcel(&mut p);
    assert_eq!(hex(p.data()), PACKAGE_TAGS);
    p.rewind();
    let back = PackageTagsList::read_from_parcel(&mut p).unwrap();
    assert_eq!(
        back.packages,
        vec![("com.a".to_string(), vec![]), ("com.b".to_string(), vec![None, Some("t1".to_string())])]
    );
}

#[test]
fn hostile_counts_do_not_allocate_or_panic() {
    let mut p = Parcel::new();
    p.write_i32(0x7fff_ffff);
    p.rewind();
    assert!(PackageTagsList::read_from_parcel(&mut p).is_err());
    for count_pos_data in [&[0x7fff_ffffu32][..], &[1, 0x7fff_ffff][..]] {
        let mut p = Parcel::new();
        p.write_str16("com.x");
        p.write_i32(1);
        for c in count_pos_data {
            p.write_i32(*c as i32);
        }
        p.rewind();
        let _ = PackageOps::read_from_parcel(&mut p); // must return, not abort
    }
}

#[test]
fn parceled_list_slices_of_our_types_use_java_class_names() {
    // `getAllPermissionGroups` / `getPackagesForOpsForDevice` return these: `int N`, class name once, then (1, element)*
    let s = ParceledListSlice::from_items(vec![PermissionGroupInfo::new("g", "android")]);
    let mut p = Parcel::new();
    s.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(p.read_i32().unwrap(), 1);
    assert_eq!(p.read_string16().unwrap().as_deref(), Some("android.content.pm.PermissionGroupInfo"));
    assert_eq!(p.read_i32().unwrap(), 1);
    let g = PermissionGroupInfo::read_from_parcel(&mut p).unwrap();
    assert_eq!(g.item.name.as_deref(), Some("g"));
    let po = ParceledListSlice::from_items(vec![PackageOps { package_name: "a".into(), uid: 1, ops: vec![] }]);
    assert_eq!(po.class_name, "android.app.AppOpsManager$PackageOps");
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// Every reader must return (an error or a value) on truncated and corrupted input: never panic, never allocate
/// by a hostile count. Truncation at every prefix and a deterministic single-byte corruption sweep of every golden.
#[test]
fn readers_survive_truncation_and_corruption() {
    type Reader = fn(&mut Parcel) -> bool;
    fn r<T: Parcelable>(p: &mut Parcel) -> bool {
        T::read_from_parcel(p).is_ok()
    }
    let all: Vec<(&str, Reader)> = vec![
        (PERMISSION_INFO, r::<PermissionInfo>),
        (PERMISSION_INFO_PURPOSES, r::<PermissionInfo>),
        (PERMISSION_GROUP_INFO, r::<PermissionGroupInfo>),
        (SPLIT_PERMISSION, r::<SplitPermissionInfoParcelable>),
        (PERMISSION_STATE, r::<PermissionState>),
        (RUNTIME_PRESENTATION, r::<RuntimePermissionPresentationInfo>),
        (ATTRIBUTION_CHAIN, r::<AttributionSourceState>),
        (ATTRIBUTION_SIMPLE, r::<AttributionSourceState>),
        (PROXY_INFO, r::<OpEventProxyInfo>),
        (NOTE_OP_EVENT, r::<NoteOpEvent>),
        (ATTRIBUTED_OP_ENTRY, r::<AttributedOpEntry>),
        (OP_ENTRY, r::<OpEntry>),
        (PACKAGE_OPS, r::<PackageOps>),
        (SYNC_NOTED_FULL, r::<SyncNotedAppOp>),
        (ASYNC_NOTED, r::<AsyncNotedAppOp>),
        (PACKAGE_TAGS, r::<PackageTagsList>),
        (SAMPLING, r::<MessageSamplingConfig>),
        (RUNTIME_MESSAGE, r::<RuntimeAppOpAccessMessage>),
    ];
    let mut ok_full = 0;
    for (hexs, read) in all {
        let b = unhex(hexs);
        assert!(read(&mut Parcel::from_bytes(b.clone())), "the golden itself reads");
        ok_full += 1;
        for n in 0..b.len() {
            let _ = read(&mut Parcel::from_bytes(b[..n].to_vec()));
        }
        for i in 0..b.len() {
            for x in [0x01u8, 0x80, 0xff] {
                let mut c = b.clone();
                c[i] ^= x;
                let _ = read(&mut Parcel::from_bytes(c));
            }
        }
    }
    assert_eq!(ok_full, 18);
}

#[test]
fn noted_ops_batch_of_note_operations_in_batch() {
    use rbabi_perm::appops::{read_noted_ops_batch, write_noted_ops_batch};
    let batch = vec![
        (
            NotedOp {
                op: 26,
                uid: 10123,
                package_name: Some("com.x".into()),
                attribution_tag: None,
                virtual_device_id: 0,
                message: Some("msg".into()),
                should_collect_async_noted_op: true,
                should_collect_message: false,
            },
            3,
        ),
        (
            NotedOp {
                op: 27,
                uid: 10200,
                package_name: Some("com.y".into()),
                attribution_tag: Some("feat".into()),
                virtual_device_id: 2,
                message: None,
                should_collect_async_noted_op: false,
                should_collect_message: true,
            },
            1,
        ),
    ];
    let mut p = Parcel::new();
    write_noted_ops_batch(&mut p, &batch);
    assert_eq!(hex(p.data()), NOTED_BATCH);
    p.rewind();
    assert_eq!(read_noted_ops_batch(&mut p).unwrap(), batch);
    assert_eq!(p.data_avail(), 0);
}
