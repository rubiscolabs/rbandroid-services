//! Scenario tests of the UriGrantsManager core: provider rules for granting, strengths, prefix grants, persistable grants
//! and their store, owners, revocation, intents/ClipData, cross-user URIs, `requireContentUriPermissionFromCaller`.
//! Expectations derive from `UriGrantsManagerService.java`, `UriPermission.java`, `UriPermissionOwner.java`, `GrantUri.java`
//! and the `ActivityManagerService` entry points.

mod common;

use common::uri_world::*;
use rbabi_intent::consts::*;
use rbabi_intent::{ClipData, ClipDescription, ClipItem, Intent};
use rbpi::core::uri::*;
use rbpi::core::*;

const R: i32 = FLAG_GRANT_READ_URI_PERMISSION;
const W: i32 = FLAG_GRANT_WRITE_URI_PERMISSION;
const P: i32 = FLAG_GRANT_PERSISTABLE_URI_PERMISSION;
const X: i32 = FLAG_GRANT_PREFIX_URI_PERMISSION;

/// A provider "docs" owned by com.owner that is exported, grants URI permissions, and protects read and write.
fn docs() -> UWorld {
    let w = UWorld::new();
    let mut p = prov("docs", true, true);
    p.read_permission = Some("com.owner.READ".into());
    p.write_permission = Some("com.owner.WRITE".into());
    w.add(p);
    w
}

fn gu(s: &str, mode: i32) -> GrantUri {
    GrantUri::new(0, u(s), mode)
}

/// The owner grants `mode` of `uri` to `target`.
fn grant(g: &mut UriGrants, w: &UWorld, target: &str, uri: &str, mode: i32) -> Vec<UriEffect> {
    g.grant_uri_permission(w, OWNER, Some(target), &u(uri), mode, 0).unwrap_or_else(|e| panic!("{e:?}"))
}

fn allowed(g: &UriGrants, uid: i32, uri: &str, mode: i32) -> bool {
    g.check_uri_permission_locked(&gu(uri, mode), uid, mode)
}

fn sec(r: Result<impl std::fmt::Debug, UriError>) -> String {
    match r {
        Err(UriError::Security(m)) => m,
        other => panic!("expected a SecurityException, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// granting and the provider rules
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn the_provider_owner_can_grant_read_and_the_grant_is_exact_and_per_uid() {
    let (mut g, w) = (UriGrants::new(), docs());
    let e = grant(&mut g, &w, "com.tgt", "content://docs/a/1", R);
    assert!(e.contains(&UriEffect::GrantImplicitAccess { target_user_id: 0, target_app_id: TGT, provider_uid: OWNER, direct: false, retain_on_update: false }));
    assert!(allowed(&g, TGT, "content://docs/a/1", R));
    assert!(!allowed(&g, TGT, "content://docs/a/1", W), "read does not give write");
    assert!(!allowed(&g, TGT, "content://docs/a/2", R), "a grant is for one URI");
    assert!(!allowed(&g, TGT, "content://docs/a/1/child", R), "and not for its children");
    assert!(!allowed(&g, OTHER, "content://docs/a/1", R), "nor for anybody else");
    let p = g.find(TGT, &gu("content://docs/a/1", 0)).unwrap();
    assert_eq!((p.mode_flags, p.global_mode_flags, p.owned_mode_flags, p.persistable_mode_flags), (R, R, 0, 0));
    assert_eq!((p.source_pkg.as_str(), p.target_pkg.as_str(), p.target_uid, p.target_user_id), ("com.owner", "com.tgt", TGT, 0));
}

#[test]
fn read_and_write_modes_accumulate() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/f", R);
    grant(&mut g, &w, "com.tgt", "content://docs/f", W);
    assert!(allowed(&g, TGT, "content://docs/f", R | W));
    assert_eq!(g.len(), 1);
}

#[test]
fn a_caller_without_access_cannot_grant() {
    let (mut g, w) = (UriGrants::new(), docs());
    let m = sec(g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/a/1"), R, 0));
    assert_eq!(m, "UID 10020 does not have permission to content://docs/a/1 [user 0]");
    assert!(g.is_empty());
}

#[test]
fn manage_documents_providers_point_to_open_document() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut p = prov("docs", true, true);
    p.read_permission = Some("android.permission.MANAGE_DOCUMENTS".into());
    w.add(p);
    let m = sec(g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/a"), R, 0));
    assert_eq!(m, "UID 10020 does not have permission to content://docs/a [user 0]; you could obtain access using ACTION_OPEN_DOCUMENT or related APIs");
}

#[test]
fn holding_the_provider_permission_lets_a_caller_grant_that_mode_only() {
    let (mut g, w) = (UriGrants::new(), docs());
    w.grant("com.owner.READ", SRC);
    g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/a/1"), R, 0).unwrap();
    assert!(allowed(&g, TGT, "content://docs/a/1", R));
    // write needs the write permission
    let m = sec(g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/a/1"), W, 0));
    assert!(m.contains("does not have permission"));
    w.grant("com.owner.WRITE", SRC);
    g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/a/1"), W, 0).unwrap();
    assert!(allowed(&g, TGT, "content://docs/a/1", R | W));
}

#[test]
fn a_grant_can_be_passed_on_only_with_enough_strength() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.src", "content://docs/a/1", R);
    // src now holds a read grant and can pass it to tgt
    g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/a/1"), R, 0).unwrap();
    assert!(allowed(&g, TGT, "content://docs/a/1", R));
    // but not write, and not a persistable grant (strength PERSISTABLE needed for that)
    assert!(sec(g.grant_uri_permission(&w, SRC, Some("com.other"), &u("content://docs/a/1"), W, 0)).contains("does not have permission"));
    assert!(sec(g.grant_uri_permission(&w, SRC, Some("com.other"), &u("content://docs/a/1"), R | P, 0)).contains("does not have permission"));
    // after the owner granted it persistable, src can pass on a persistable one
    grant(&mut g, &w, "com.src", "content://docs/a/1", R | P);
    g.grant_uri_permission(&w, SRC, Some("com.other"), &u("content://docs/a/1"), R | P, 0).unwrap();
    assert!(g.find(OTHER, &gu("content://docs/a/1", 0)).unwrap().persistable_mode_flags == R);
}

#[test]
fn a_provider_that_does_not_grant_refuses() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut p = prov("nogrant", true, false);
    p.read_permission = Some("com.owner.READ".into());
    w.add(p);
    let m = sec(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://nogrant/x"), R, 0));
    assert_eq!(m, "Provider com.owner/com.owner.Provider does not allow granting of Uri permissions (uri content://nogrant/x [user 0])");
}

#[test]
fn grant_uri_permission_patterns_restrict_the_paths() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut p = prov("pat", true, false);
    p.read_permission = Some("com.owner.READ".into());
    p.uri_permission_patterns = vec![pat("/public/", rbabi_intent::pattern::PATTERN_PREFIX), pat("/exact", rbabi_intent::pattern::PATTERN_LITERAL)];
    w.add(p);
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://pat/public/a"), R, 0).unwrap();
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://pat/exact"), R, 0).unwrap();
    assert!(allowed(&g, TGT, "content://pat/public/a", R) && allowed(&g, TGT, "content://pat/exact", R));
    let m = sec(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://pat/private/a"), R, 0));
    assert!(m.starts_with("Provider com.owner/com.owner.Provider does not allow granting of Uri permissions"));
    // a pattern list replaces the grantUriPermissions boolean (even when it is true)
    let mut q = prov("pat2", true, true);
    q.read_permission = Some("com.owner.READ".into());
    q.uri_permission_patterns = vec![pat("/only/", rbabi_intent::pattern::PATTERN_PREFIX)];
    w.add(q);
    assert!(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://pat2/other"), R, 0).is_err());
}

#[test]
fn an_unprotected_provider_needs_no_grant_for_a_basic_read() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    w.add(prov("open", true, true));
    let e = g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://open/x"), R, 0).unwrap();
    assert!(g.is_empty(), "the target can already read it: no record, only implicit visibility");
    assert!(e.iter().any(|x| matches!(x, UriEffect::GrantImplicitAccess { target_app_id: TGT, provider_uid: OWNER, .. })));
}

#[test]
fn prefix_and_persistable_requests_make_records_even_when_the_target_holds_access() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    w.add(prov("open", true, true));
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://open/x"), R | P, 0).unwrap();
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://open/y"), R | X, 0).unwrap();
    assert_eq!(g.len(), 2);
    assert_eq!(g.find(TGT, &gu("content://open/x", 0)).unwrap().persistable_mode_flags, R);
    assert!(g.find(TGT, &gu("content://open/y", X)).is_some_and(|p| p.uri.prefix));
}

#[test]
fn a_provider_that_is_not_exported_can_still_grant_for_its_owner() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    w.add(prov("private", false, true));
    // the target has no access (not exported), the owner may grant
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://private/x"), R, 0).unwrap();
    assert!(allowed(&g, TGT, "content://private/x", R));
    // another app cannot: it does not hold the provider
    assert!(g.grant_uri_permission(&w, SRC, Some("com.other"), &u("content://private/x"), R, 0).is_err());
}

#[test]
fn path_permissions_override_the_provider_defaults() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut p = prov("paths", true, true);
    p.path_permissions = vec![PathPermission { pattern: pat("/secret", rbabi_intent::pattern::PATTERN_PREFIX), read_permission: Some("com.owner.SECRET".into()), write_permission: None }];
    w.add(p);
    // /open has no protection: anybody can read, so no record is needed
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://paths/open/a"), R, 0).unwrap();
    assert!(g.is_empty());
    // /secret needs a grant for the target, and the caller must hold it too
    assert!(g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://paths/secret/a"), R, 0).is_err());
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://paths/secret/a"), R, 0).unwrap();
    assert!(allowed(&g, TGT, "content://paths/secret/a", R));
    // an app that holds the path permission can read without a grant, and grant others
    w.grant("com.owner.SECRET", SRC);
    g.grant_uri_permission(&w, SRC, Some("com.other"), &u("content://paths/secret/b"), R, 0).unwrap();
    assert!(allowed(&g, OTHER, "content://paths/secret/b", R));
    // write on /secret is not protected by the path permission (write_permission None) and the provider has none
    assert!(g.check_holding_permissions(&w, &w.providers.borrow()["paths"], &gu("content://paths/secret/z", 0), TGT, W));
}

#[test]
fn force_uri_permissions_always_grants_and_asks_the_provider() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut p = prov("force", true, true);
    p.force_uri_permissions = true;
    w.add(p);
    // even a basic grant of something the target "holds" creates a record when the provider forces permissions
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://force/x"), R, 0).unwrap();
    assert_eq!(g.len(), 1);
    // holding permissions for such a provider is the provider's answer
    let pi = w.providers.borrow()["force"].clone();
    assert!(!g.check_holding_permissions(&w, &pi, &gu("content://force/x", 0), SRC, R));
    w.forced_ok.borrow_mut().insert(SRC);
    assert!(g.check_holding_permissions(&w, &pi, &gu("content://force/x", 0), SRC, R));
    // a different user cannot be asked: denied
    assert!(!g.check_holding_permissions_internal(&w, &pi, &gu("content://force/x", 0), SRC + 100000, R, true));
}

#[test]
fn the_system_cannot_issue_grants_on_its_own_except_for_two_settings_authorities() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut p = prov("com.android.settings.files", true, true);
    p.read_permission = Some("x".into());
    w.add(p);
    w.add(prov("docs", true, true));
    // system -> -1 for a normal authority: nothing is granted, no error
    let e = g.grant_uri_permission(&w, SYSTEM_UID, Some("com.tgt"), &u("content://docs/a"), R, 0).unwrap();
    assert!(e.is_empty() && g.is_empty());
    // the exempt authority is processed (system holds the provider through the component permission... it is not the owner:
    // the check of the caller's own access applies and fails for lack of a provider permission)
    let r = g.grant_uri_permission(&w, SYSTEM_UID, Some("com.tgt"), &u("content://com.android.settings.files/x"), R, 0);
    assert!(r.is_err(), "the exempt authority goes through the normal checks");
}

#[test]
fn an_unknown_provider_or_package_or_a_non_content_uri_is_silently_ignored() {
    let (mut g, w) = (UriGrants::new(), docs());
    assert!(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://nobody/x"), R, 0).unwrap().is_empty());
    assert!(g.grant_uri_permission(&w, OWNER, Some("com.unknown"), &u("content://docs/x"), R, 0).unwrap().is_empty());
    assert!(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("file:///sdcard/x"), R, 0).unwrap().is_empty());
    assert!(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://docs/x"), P, 0).unwrap().is_empty(), "no read/write bit: not an access mode");
    assert!(g.is_empty());
}

#[test]
fn grant_uri_permission_validates_its_arguments() {
    let (mut g, w) = (UriGrants::new(), docs());
    assert_eq!(g.grant_uri_permission(&w, OWNER, None, &u("content://docs/x"), R, 0), Err(UriError::IllegalArgument("null target".into())));
    assert_eq!(
        g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://docs/x"), R | 0x100, 0),
        Err(UriError::IllegalArgument("Requested flags 0x101, but only 0xc3 are allowed".into()))
    );
    // a target the caller may not see is silently ignored
    w.hidden_packages.borrow_mut().insert("com.tgt".into());
    assert!(g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://docs/x"), R, 0).unwrap().is_empty());
    assert!(g.is_empty());
}

// ---------------------------------------------------------------------------------------------------------------
// prefix grants
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn a_prefix_grant_covers_the_subtree_by_path_segments() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/tree/a", R | X);
    assert!(allowed(&g, TGT, "content://docs/tree/a", R));
    assert!(allowed(&g, TGT, "content://docs/tree/a/b/c", R));
    assert!(!allowed(&g, TGT, "content://docs/tree/ab", R), "segments, not characters");
    assert!(!allowed(&g, TGT, "content://docs/tree", R));
    assert!(!allowed(&g, TGT, "content://docs/tree/a/b", W));
    assert!(!allowed(&g, TGT, "content://other/tree/a/b", R), "authority must match");
    // the prefix record is distinct from the exact one
    assert!(g.find(TGT, &gu("content://docs/tree/a", X)).is_some());
    assert!(g.find(TGT, &gu("content://docs/tree/a", 0)).is_none());
}

#[test]
fn a_prefix_grant_lets_the_holder_grant_inside_the_subtree() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.src", "content://docs/tree/a", R | X);
    g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/tree/a/b"), R, 0).unwrap();
    assert!(allowed(&g, TGT, "content://docs/tree/a/b", R));
    assert!(g.grant_uri_permission(&w, SRC, Some("com.tgt"), &u("content://docs/tree/zzz"), R, 0).is_err());
}

// ---------------------------------------------------------------------------------------------------------------
// persistable grants
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn take_and_release_persistable_permissions() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/f", R | W | P);
    assert_eq!(g.find(TGT, &gu("content://docs/f", 0)).unwrap().persistable_mode_flags, R | W);
    // nothing persisted yet
    assert!(g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap().is_empty());
    let e = g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), R, None, 0, 1_000).unwrap();
    assert_eq!(e, vec![UriEffect::SchedulePersist]);
    let list = g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap();
    assert_eq!(list, vec![UriPermissionInfo { uri: u("content://docs/f"), mode_flags: R, persisted_time: 1_000 }]);
    // taking again changes nothing, taking write adds it
    assert!(g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), R, None, 0, 2_000).unwrap().is_empty());
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), W, None, 0, 3_000).unwrap();
    assert_eq!(g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap()[0].mode_flags, R | W);
    // the persisted grant is "persistable strength": it can be passed on persistably
    assert!(allowed(&g, TGT, "content://docs/f", R | P));
    // release read
    g.release_persistable_uri_permission(&w, TGT, &u("content://docs/f"), R, None, 0).unwrap();
    assert_eq!(g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap()[0].mode_flags, W);
    // release everything: the persisted time is cleared and the global read/write the owner gave is still there
    g.release_persistable_uri_permission(&w, TGT, &u("content://docs/f"), W, None, 0).unwrap();
    assert!(g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap().is_empty());
    assert!(allowed(&g, TGT, "content://docs/f", R | W), "the plain (global) grant stays until revoked");
}

#[test]
fn persistable_permissions_need_a_persistable_grant() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/f", R);
    assert_eq!(
        sec(g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), R, None, 0, 1)),
        "No persistable permission grants found for UID 10030 and Uri content://docs/f"
    );
    grant(&mut g, &w, "com.tgt", "content://docs/f", R | P);
    // write was never offered as persistable
    assert!(g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), W, None, 0, 1).is_err());
    assert!(g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), R | W, None, 0, 1).is_err());
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), R, None, 0, 1).unwrap();
    // only read and write are valid arguments
    assert!(matches!(g.take_persistable_uri_permission(&w, TGT, &u("content://docs/f"), P, None, 0, 1), Err(UriError::IllegalArgument(_))));
    // releasing something that was never granted
    assert_eq!(
        sec(g.release_persistable_uri_permission(&w, OTHER, &u("content://docs/f"), R, None, 0)),
        "No permission grants found for UID 10040 and Uri content://docs/f"
    );
    // ... but not when releasing on behalf of a package
    assert!(g.release_persistable_uri_permission(&w, OTHER, &u("content://docs/f"), R, Some("com.other"), 0).is_ok());
}

#[test]
fn a_prefix_persistable_grant_can_be_taken_through_its_root_uri() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/tree", R | P | X);
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/tree"), R, None, 0, 5).unwrap();
    let p = g.find(TGT, &gu("content://docs/tree", X)).unwrap();
    assert_eq!((p.persisted_mode_flags, p.persisted_create_time), (R, 5));
}

#[test]
fn persisted_grants_survive_through_the_store_and_are_validated_on_restore() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/with space/tab\there", R | W | P);
    grant(&mut g, &w, "com.tgt", "content://docs/tree", R | P | X);
    grant(&mut g, &w, "com.other", "content://docs/plain", R);
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/with space/tab\there"), R | W, None, 0, 111).unwrap();
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/tree"), R, None, 0, 222).unwrap();
    assert!(g.is_dirty());
    let store = MemoryStore::default();
    assert_eq!(g.persist(&store).unwrap(), 2, "only persisted grants are written");
    assert!(!g.is_dirty());

    // a fresh manager restores them
    let mut h = UriGrants::new();
    let (n, effects) = h.restore(&w, &store, 999).unwrap();
    assert_eq!(n, 2);
    assert_eq!(effects.len(), 2);
    let p = h.find(TGT, &gu("content://docs/with space/tab\there", 0)).unwrap();
    assert_eq!((p.mode_flags, p.persisted_mode_flags, p.persistable_mode_flags, p.persisted_create_time), (R | W, R | W, R | W, 111));
    assert_eq!(p.global_mode_flags, 0, "the non persisted global grant does not come back");
    assert!(h.find(TGT, &gu("content://docs/tree", X)).is_some());
    assert!(h.find(OTHER, &gu("content://docs/plain", 0)).is_none());

    // the provider changed hands (now another package): the grant is dropped
    let mut stolen = prov("docs", true, true);
    stolen.package = "com.thief".into();
    w.add(stolen);
    let mut k = UriGrants::new();
    assert_eq!(k.restore(&w, &store, 0).unwrap().0, 0);
    // and a target that is gone is dropped too
    w.add(prov("docs", true, true));
    w.packages.borrow_mut().remove("com.tgt");
    let mut m = UriGrants::new();
    assert_eq!(m.restore(&w, &store, 0).unwrap().0, 0);
}

#[test]
fn the_text_format_round_trips_and_ignores_garbage() {
    let grants = vec![
        PersistedGrant { source_user_id: 0, target_user_id: 10, source_pkg: "a".into(), target_pkg: "b".into(), uri: "content://x/y\tz\n\\q".into(), prefix: true, mode_flags: 3, created_time: -5 },
        PersistedGrant { source_user_id: 1, target_user_id: 1, source_pkg: "p\tq".into(), target_pkg: "r".into(), uri: "content://x".into(), prefix: false, mode_flags: 1, created_time: 9 },
    ];
    let text = render(&grants);
    assert_eq!(parse(&text), grants);
    assert!(parse("not the header\n1\t2\n").is_empty());
    let with_bad = format!("{text}garbage line\n1\t2\tonly three\n");
    assert_eq!(parse(&with_bad), grants);
    // an absent store is nothing
    let g = UriGrants::new();
    assert_eq!(g.snapshot_persisted(), vec![]);
    let (mut h, w) = (UriGrants::new(), docs());
    assert_eq!(h.restore(&w, &MemoryStore::default(), 0).unwrap().0, 0);
}

#[test]
fn file_store_writes_atomically_and_reads_back() {
    let dir = std::env::temp_dir().join(format!("rbpi-uri-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = FileStore(dir.join("urigrants.txt"));
    assert_eq!(store.load().unwrap(), None);
    store.save("hello").unwrap();
    assert_eq!(store.load().unwrap().as_deref(), Some("hello"));
    store.save("second").unwrap();
    assert_eq!(store.load().unwrap().as_deref(), Some("second"));
    assert!(!dir.join("urigrants.tmp").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn at_most_512_persisted_grants_per_uid_the_oldest_are_dropped() {
    let (mut g, w) = (UriGrants::new(), docs());
    for i in 0..(MAX_PERSISTED_URI_GRANTS + 3) {
        let uri = format!("content://docs/n/{i}");
        grant(&mut g, &w, "com.tgt", &uri, R | P);
        g.take_persistable_uri_permission(&w, TGT, &u(&uri), R, None, 0, 1000 + i as i64).unwrap();
    }
    let persisted = g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap();
    assert_eq!(persisted.len(), MAX_PERSISTED_URI_GRANTS);
    let oldest = persisted.iter().map(|p| p.persisted_time).min().unwrap();
    assert!(oldest > 1000, "the first ones were trimmed ({oldest})");
}

// ---------------------------------------------------------------------------------------------------------------
// revoking
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn the_holder_of_the_provider_revokes_the_subtree_for_everybody() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a/1", R);
    grant(&mut g, &w, "com.other", "content://docs/a/2", R | W);
    grant(&mut g, &w, "com.tgt", "content://docs/b/1", R);
    g.revoke_uri_permission(&w, OWNER, None, Some(&u("content://docs/a")), R | W, 0);
    assert!(!allowed(&g, TGT, "content://docs/a/1", R));
    assert!(!allowed(&g, OTHER, "content://docs/a/2", R));
    assert!(allowed(&g, TGT, "content://docs/b/1", R), "another subtree stays");
    assert_eq!(g.len(), 1);
}

#[test]
fn revoking_for_one_package_leaves_the_others() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    grant(&mut g, &w, "com.other", "content://docs/a", R);
    g.revoke_uri_permission(&w, OWNER, Some("com.tgt"), Some(&u("content://docs/a")), R, 0);
    assert!(!allowed(&g, TGT, "content://docs/a", R));
    assert!(allowed(&g, OTHER, "content://docs/a", R));
}

#[test]
fn revoking_only_one_mode_keeps_the_other() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R | W);
    g.revoke_uri_permission(&w, OWNER, None, Some(&u("content://docs/a")), W, 0);
    assert!(allowed(&g, TGT, "content://docs/a", R));
    assert!(!allowed(&g, TGT, "content://docs/a", W));
}

#[test]
fn a_caller_without_provider_access_revokes_only_grants_made_to_itself() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.src", "content://docs/a", R);
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    // src has no provider-level permission: only its own grant goes
    g.revoke_uri_permission(&w, SRC, None, Some(&u("content://docs/a")), R, 0);
    assert!(!allowed(&g, SRC, "content://docs/a", R));
    assert!(allowed(&g, TGT, "content://docs/a", R));
}

#[test]
fn revoke_ignores_null_uri_bad_mode_and_unknown_provider() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    assert!(g.revoke_uri_permission(&w, OWNER, None, None, R, 0).is_empty());
    assert!(g.revoke_uri_permission(&w, OWNER, None, Some(&u("content://docs/a")), P, 0).is_empty());
    assert!(g.revoke_uri_permission(&w, OWNER, None, Some(&u("content://nobody/a")), R, 0).is_empty());
    assert!(allowed(&g, TGT, "content://docs/a", R));
}

#[test]
fn revoking_persisted_grants_schedules_a_persist() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R | P);
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/a"), R, None, 0, 1).unwrap();
    let e = g.revoke_uri_permission(&w, OWNER, None, Some(&u("content://docs/a")), R, 0);
    assert_eq!(e, vec![UriEffect::SchedulePersist]);
    assert!(g.is_empty());
}

// ---------------------------------------------------------------------------------------------------------------
// owners
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn owner_grants_die_with_the_owner() {
    let (mut g, w) = (UriGrants::new(), docs());
    let o = g.new_owner("activity-1");
    g.grant_uri_permission_from_owner(&w, OWNER, o, OWNER, Some("com.tgt"), Some(&u("content://docs/a")), R, 0, 0, SYSTEM_UID).unwrap();
    let p = g.find(TGT, &gu("content://docs/a", 0)).unwrap();
    assert_eq!((p.owned_mode_flags, p.global_mode_flags, p.mode_flags), (R, 0, R));
    assert_eq!(p.read_owners(), vec![o]);
    assert!(allowed(&g, TGT, "content://docs/a", R));
    g.remove_owner(o);
    assert!(!allowed(&g, TGT, "content://docs/a", R));
    assert!(g.is_empty());
    assert!(!g.owner_exists(o));
}

#[test]
fn two_owners_must_both_go_and_a_global_grant_outlives_them() {
    let (mut g, w) = (UriGrants::new(), docs());
    let (o1, o2) = (g.new_owner("1"), g.new_owner("2"));
    for o in [o1, o2] {
        g.grant_uri_permission_from_owner(&w, OWNER, o, OWNER, Some("com.tgt"), Some(&u("content://docs/a")), R, 0, 0, SYSTEM_UID).unwrap();
    }
    g.remove_owner(o1);
    assert!(allowed(&g, TGT, "content://docs/a", R), "o2 still holds it");
    g.remove_owner(o2);
    assert!(!allowed(&g, TGT, "content://docs/a", R));
    // a plain grant plus an owner grant: removing the owner leaves the plain one
    let o3 = g.new_owner("3");
    grant(&mut g, &w, "com.tgt", "content://docs/b", R);
    g.grant_uri_permission_from_owner(&w, OWNER, o3, OWNER, Some("com.tgt"), Some(&u("content://docs/b")), R | W, 0, 0, SYSTEM_UID).unwrap();
    g.remove_owner(o3);
    assert!(allowed(&g, TGT, "content://docs/b", R));
    assert!(!allowed(&g, TGT, "content://docs/b", W));
}

#[test]
fn owner_read_and_write_are_tracked_separately_and_revoked_selectively() {
    let (mut g, w) = (UriGrants::new(), docs());
    let o = g.new_owner("drag");
    g.grant_uri_permission_from_owner(&w, OWNER, o, OWNER, Some("com.tgt"), Some(&u("content://docs/a")), R | W, 0, 0, SYSTEM_UID).unwrap();
    g.revoke_from_owner(o, Some(&u("content://docs/a")), W, 0, None, USER_ALL).unwrap();
    assert!(allowed(&g, TGT, "content://docs/a", R));
    assert!(!allowed(&g, TGT, "content://docs/a", W));
    // filtering by target package / user
    g.revoke_from_owner(o, Some(&u("content://docs/a")), R, 0, Some("com.other"), USER_ALL).unwrap();
    assert!(allowed(&g, TGT, "content://docs/a", R), "another target: nothing removed");
    g.revoke_from_owner(o, None, R, 0, Some("com.tgt"), 0).unwrap();
    assert!(!allowed(&g, TGT, "content://docs/a", R));
    assert!(g.revoke_from_owner(rbpi::core::uri::OwnerId(999), None, R, 0, None, USER_ALL).is_err());
}

#[test]
fn grant_from_owner_validates_like_the_service() {
    let (mut g, w) = (UriGrants::new(), docs());
    let o = g.new_owner("x");
    let call = |g: &mut UriGrants, ipc: i32, owner: OwnerId, from: i32, pkg: Option<&str>, uri: Option<&str>| {
        let uri = uri.map(u);
        g.grant_uri_permission_from_owner(&w, ipc, owner, from, pkg, uri.as_ref(), R, 0, 0, SYSTEM_UID)
    };
    assert_eq!(call(&mut g, OWNER, OwnerId(77), OWNER, Some("com.tgt"), Some("content://docs/a")), Err(UriError::IllegalArgument("Unknown owner: 77".into())));
    assert_eq!(call(&mut g, SRC, o, OWNER, Some("com.tgt"), Some("content://docs/a")), Err(UriError::Security("nice try".into())));
    assert_eq!(call(&mut g, OWNER, o, OWNER, None, Some("content://docs/a")), Err(UriError::IllegalArgument("null target".into())));
    assert_eq!(call(&mut g, OWNER, o, OWNER, Some("com.tgt"), None), Err(UriError::IllegalArgument("null uri".into())));
    // the system may grant on behalf of others
    assert!(call(&mut g, SYSTEM_UID, o, OWNER, Some("com.tgt"), Some("content://docs/a")).is_ok());
    assert!(allowed(&g, TGT, "content://docs/a", R));
}

#[test]
fn removing_a_package_removes_grants_to_it_and_optionally_from_it() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    grant(&mut g, &w, "com.other", "content://docs/b", R | P);
    g.take_persistable_uri_permission(&w, OTHER, &u("content://docs/b"), R, None, 0, 1).unwrap();
    // uninstall of the target
    g.remove_for_package(Some("com.tgt"), 0, false, false).unwrap();
    assert!(!allowed(&g, TGT, "content://docs/a", R));
    // not persistable: the persisted grant of other survives a non-persistable removal
    g.remove_for_package(Some("com.other"), 0, false, false).unwrap();
    assert!(allowed(&g, OTHER, "content://docs/b", R), "persisted modes keep the permission alive");
    // persistable removal
    g.remove_for_package(Some("com.other"), 0, true, false).unwrap();
    assert!(!allowed(&g, OTHER, "content://docs/b", R));
    // removing the source package removes what it granted, unless target-only
    grant(&mut g, &w, "com.tgt", "content://docs/c", R);
    g.remove_for_package(Some("com.owner"), 0, true, true).unwrap();
    assert!(allowed(&g, TGT, "content://docs/c", R), "targetOnly leaves grants made by the package");
    g.remove_for_package(Some("com.owner"), 0, true, false).unwrap();
    assert!(!allowed(&g, TGT, "content://docs/c", R));
    // must narrow
    assert!(g.remove_for_package(None, USER_ALL, true, false).is_err());
}

#[test]
fn downloads_grants_are_kept_by_non_persistable_removals() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    w.add(prov("downloads", true, true));
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://downloads/1"), R | X, 0).unwrap();
    g.remove_for_package(Some("com.tgt"), 0, false, false).unwrap();
    assert!(allowed(&g, TGT, "content://downloads/1", R), "DownloadManager grants are not regranted lazily: kept");
    g.remove_for_package(Some("com.tgt"), 0, true, false).unwrap();
    assert!(g.is_empty());
}

#[test]
fn clearing_granted_permissions_of_a_package_and_listing_them() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R | P);
    grant(&mut g, &w, "com.tgt", "content://docs/b", R | P);
    grant(&mut g, &w, "com.other", "content://docs/c", R | P);
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/a"), R, None, 0, 1).unwrap();
    g.take_persistable_uri_permission(&w, OTHER, &u("content://docs/c"), R, None, 0, 1).unwrap();
    let listed = g.get_granted_uri_permissions(Some("com.tgt"), 0);
    assert_eq!(listed, vec![GrantedUriPermission { uri: u("content://docs/a"), package_name: Some("com.tgt".into()) }], "only persisted ones");
    assert_eq!(g.get_granted_uri_permissions(None, 0).len(), 2);
    assert!(g.get_granted_uri_permissions(Some("com.tgt"), 10).is_empty());
    g.clear_granted_uri_permissions("com.tgt", 0).unwrap();
    assert!(!allowed(&g, TGT, "content://docs/a", R) && !allowed(&g, TGT, "content://docs/b", R));
    assert!(allowed(&g, OTHER, "content://docs/c", R));
}

// ---------------------------------------------------------------------------------------------------------------
// public queries
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn get_uri_permissions_incoming_outgoing_and_the_identity_check() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R | P);
    g.take_persistable_uri_permission(&w, TGT, &u("content://docs/a"), R, None, 0, 7).unwrap();
    grant(&mut g, &w, "com.tgt", "content://docs/plain", R);
    // incoming for tgt: what tgt was granted (all, or persisted only)
    assert_eq!(g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, false).unwrap().len(), 2);
    assert_eq!(g.get_uri_permissions(&w, TGT, Some("com.tgt"), true, true).unwrap().len(), 1);
    // outgoing for the owner: what its provider granted
    assert_eq!(g.get_uri_permissions(&w, OWNER, Some("com.owner"), false, false).unwrap().len(), 2);
    // asking for somebody else's package
    assert_eq!(sec(g.get_uri_permissions(&w, SRC, Some("com.tgt"), true, false)), "Package com.tgt does not belong to calling UID 10020");
    assert_eq!(g.get_uri_permissions(&w, SRC, None, true, false), Err(UriError::NullPointer("packageName".into())));
}

#[test]
fn check_uri_permission_for_caller_rules() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    let chk = |g: &UriGrants, system_pid: bool, uid: i32, uri: &str, mode: i32| g.check_uri_permission_for_caller(&w, SRC, system_pid, &u(uri), uid, mode, 0, false).unwrap();
    assert!(chk(&g, false, TGT, "content://docs/a", R));
    assert!(!chk(&g, false, TGT, "content://docs/a", W));
    assert!(!chk(&g, false, OTHER, "content://docs/a", R));
    assert!(chk(&g, true, OTHER, "content://docs/a", R), "our own process gets to do everything");
    assert!(chk(&g, false, 0, "content://docs/zzz", R), "root too");
    // the batch version, with a user embedded in the second URI (different user: not granted)
    let uris = [u("content://docs/a"), u("content://10@docs/a"), u("content://docs/b")];
    assert_eq!(g.check_uri_permissions_for_caller(&w, SRC, false, &uris, TGT, R, 0), vec![true, false, false]);
}

#[test]
fn check_content_uri_permission_full_combines_provider_access_and_grants() {
    let (mut g, w) = (UriGrants::new(), docs());
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    let full = |g: &UriGrants, uid: i32, uri: &str, mode: i32| g.check_content_uri_permission_full(&w, &gu(uri, 0), uid, mode);
    assert_eq!(full(&g, TGT, "content://docs/a", R), Ok(true));
    assert_eq!(full(&g, TGT, "content://docs/a", W), Ok(false));
    assert_eq!(full(&g, OWNER, "content://docs/zzz", W), Ok(true), "the provider's own app");
    assert_eq!(full(&g, SYSTEM_UID, "content://docs/zzz", W), Ok(true));
    assert_eq!(full(&g, SRC, "content://docs/a", R), Ok(false));
    assert_eq!(full(&g, SRC, "content://nobody/a", R), Ok(false), "no such provider");
    w.grant("com.owner.READ", SRC);
    assert_eq!(full(&g, SRC, "content://docs/a", R), Ok(true), "a provider-level permission");
    assert!(matches!(full(&g, -1, "content://docs/a", R), Err(UriError::IllegalArgument(_))));
    assert!(matches!(full(&g, SRC, "file:///x", R), Err(UriError::IllegalArgument(_))));
    assert!(matches!(full(&g, SRC, "content://docs/a", P), Err(UriError::IllegalArgument(_))));
}

#[test]
fn authority_grants_for_the_provider_lookup() {
    let (mut g, w) = (UriGrants::new(), UWorld::new());
    let mut multi = prov("one;two", true, true);
    multi.read_permission = Some("x".into());
    w.add(multi);
    g.grant_uri_permission(&w, OWNER, Some("com.tgt"), &u("content://two/a"), R, 0).unwrap();
    let pi = w.providers.borrow()["one"].clone();
    assert!(g.check_authority_grants(TGT, &pi, 0, true));
    assert!(!g.check_authority_grants(TGT, &pi, 10, true), "another user");
    assert!(g.check_authority_grants(TGT, &pi, 10, false));
    assert!(!g.check_authority_grants(SRC, &pi, 0, true));
    assert!(pi.matches_authority(Some("two")) && !pi.matches_authority(Some("three")));
}

// ---------------------------------------------------------------------------------------------------------------
// intents, ClipData, flags
// ---------------------------------------------------------------------------------------------------------------

fn clip(items: Vec<ClipItem>) -> ClipData {
    ClipData::new(ClipDescription::new(Some("l"), &["text/uri-list"]), items)
}

fn from_intent(g: &mut UriGrants, w: &UWorld, i: &Intent, caller: i32) -> Result<Option<NeededUriGrants>, UriError> {
    let mut e = Vec::new();
    g.check_grant_uri_permission_from_intent(w, &mut e, Some(i), caller, "com.tgt", 0, None, None)
}

#[test]
fn an_intent_with_data_and_clip_uris_needs_all_of_them_granted() {
    let (mut g, w) = (UriGrants::new(), docs());
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    i.set_flags(R);
    i.clip_data = Some(clip(vec![
        ClipItem { uri: Some(u("content://docs/b")), ..Default::default() },
        ClipItem { text: Some("text only".into()), ..Default::default() },
        ClipItem { uri: Some(u("file:///not/content")), ..Default::default() },
    ]));
    let needed = from_intent(&mut g, &w, &i, OWNER).unwrap().expect("something to grant");
    assert_eq!((needed.target_pkg.as_str(), needed.target_uid, needed.flags), ("com.tgt", TGT, R));
    let uris: Vec<String> = needed.uris.iter().map(|g| g.uri.to_string()).collect();
    assert_eq!(uris, vec!["content://docs/a", "content://docs/b"], "the file: URI and the text item are not grantable");
    // nothing is granted until the unchecked step
    assert!(g.is_empty());
    let e = g.grant_unchecked_from_intent(&w, Some(&needed), None);
    assert_eq!(e.len(), 2);
    assert!(allowed(&g, TGT, "content://docs/a", R) && allowed(&g, TGT, "content://docs/b", R));
}

#[test]
fn an_intent_without_grant_flags_or_uris_needs_nothing() {
    let (mut g, w) = (UriGrants::new(), docs());
    assert_eq!(from_intent(&mut g, &w, &Intent::with_action("X"), OWNER), Ok(None));
    let no_flag = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    assert_eq!(from_intent(&mut g, &w, &no_flag, OWNER), Ok(None));
    assert_eq!(g.check_grant_uri_permission_from_intent(&w, &mut Vec::new(), None, OWNER, "com.tgt", 0, None, None), Ok(None));
    // unknown target package: nothing
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    i.set_flags(R);
    let mut e = Vec::new();
    assert_eq!(g.check_grant_uri_permission_from_intent(&w, &mut e, Some(&i), OWNER, "com.nobody", 0, None, None), Ok(None));
}

#[test]
fn clip_item_intents_are_searched_recursively_with_the_outer_mode() {
    let (mut g, w) = (UriGrants::new(), docs());
    let inner = {
        let mut i = Intent::with_action_and_data("INNER", u("content://docs/inner"));
        i.set_flags(W); // the inner intent's own flags do not matter: the outer mode is used
        i
    };
    let mut outer = Intent::with_action("OUTER");
    outer.set_flags(R);
    outer.clip_data = Some(clip(vec![ClipItem { intent: Some(inner), ..Default::default() }]));
    let needed = from_intent(&mut g, &w, &outer, OWNER).unwrap().unwrap();
    assert_eq!(needed.flags, R);
    assert_eq!(needed.uris.iter().next().unwrap().uri.to_string(), "content://docs/inner");
}

#[test]
fn a_caller_that_may_not_grant_makes_the_whole_intent_fail() {
    let (mut g, w) = (UriGrants::new(), docs());
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    i.set_flags(R);
    let m = sec(from_intent(&mut g, &w, &i, SRC));
    assert_eq!(m, "UID 10020 does not have permission to content://docs/a [user 0]");
}

#[test]
fn content_user_hint_and_embedded_users_select_the_source_user() {
    let (mut g, w) = (UriGrants::new(), docs());
    // default hint (USER_CURRENT) = the caller's user
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    i.set_flags(R);
    assert_eq!(from_intent(&mut g, &w, &i, OWNER).unwrap().unwrap().uris.iter().next().unwrap().source_user_id, 0);
    // an explicit hint
    i.content_user_hint = 10;
    // the grant is for user 10: the owner (user 0) needs INTERACT_ACROSS_USERS to act there
    assert!(matches!(from_intent(&mut g, &w, &i, OWNER), Err(UriError::Security(_))));
    w.grant(PERM_INTERACT_ACROSS_USERS, OWNER);
    let n = from_intent(&mut g, &w, &i, OWNER).unwrap().unwrap();
    assert_eq!(n.uris.iter().next().unwrap().source_user_id, 10);
    // an embedded user in the authority wins and is stripped
    let r = GrantUri::resolve(0, &u("content://10@docs/a/b"), R);
    assert_eq!((r.source_user_id, r.uri.to_string().as_str()), (10, "content://docs/a/b"));
    assert_eq!(GrantUri::resolve(3, &u("file:///x"), R).source_user_id, 3);
    assert_eq!(maybe_add_user_id(&u("content://docs/a"), 10).to_string(), "content://10@docs/a");
    assert_eq!(maybe_add_user_id(&u("content://10@docs/a"), 11).to_string(), "content://10@docs/a", "an existing user stays");
    assert_eq!(maybe_add_user_id(&u("content://docs/a"), USER_CURRENT).to_string(), "content://docs/a");
    assert_eq!(maybe_add_user_id(&u("file:///a"), 10).to_string(), "file:///a");
    assert_eq!(user_id_from_authority(Some("x@y"), 5), USER_NULL, "a bad number");
    assert_eq!(user_id_from_authority(Some("12@y"), 5), 12);
    assert_eq!(user_id_from_authority(None, 5), 5);
    assert_eq!(uri_without_user_id(&u("content://12@docs/a")).to_string(), "content://docs/a");
}

#[test]
fn cross_user_basic_grants_are_special_cased() {
    let (g, w) = (UriGrants::new(), UWorld::new());
    // a provider that does not grant URI permissions, open to everyone
    w.add(prov("open", true, false));
    w.packages.borrow_mut().insert("com.tgt".into(), TGT);
    // the owner (user 0) grants a basic read of a user-0 URI to the user-10 copy of tgt: allowed (special cross-user grant:
    // the provider is open for the caller without uid permissions), but with advanced flags it is refused
    let mut e = Vec::new();
    let tgt10 = TGT + 10 * 100000;
    let r = g.check_grant_uri_permission(&w, &mut e, OWNER, Some("com.tgt"), &gu("content://open/a", 0), R, tgt10);
    assert!(r.is_ok(), "{r:?}");
    let adv = g.check_grant_uri_permission(&w, &mut e, OWNER, Some("com.tgt"), &gu("content://open/a", X), R | X, tgt10);
    let m = sec(adv);
    assert!(m.starts_with("Provider com.owner/com.owner.Provider does not allow granting of advanced Uri permissions"), "{m}");
}

#[test]
fn require_content_uri_permission_from_caller_is_enforced_when_launching() {
    let (mut g, w) = (UriGrants::new(), docs());
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    i.set_flags(R);
    let run = |g: &mut UriGrants, caller: i32, req: Option<i32>, hash: Option<i32>| {
        let mut e = Vec::new();
        g.check_grant_uri_permission_from_intent(&w, &mut e, Some(&i), caller, "com.tgt", 0, req, hash)
    };
    // the owner holds read: allowed for READ, not for WRITE ... it owns the provider so both
    assert!(run(&mut g, OWNER, Some(CONTENT_URI_PERMISSION_READ), None).is_ok());
    // an app with nothing: refused with the activity's required access in the text
    let m = sec(run(&mut g, SRC, Some(CONTENT_URI_PERMISSION_READ), None));
    assert_eq!(m, "You can't launch this activity because you don't have the required read access to content://docs/a [user 0]".replace(" [user 0]", ""));
    let m = sec(run(&mut g, SRC, Some(CONTENT_URI_PERMISSION_READ_AND_WRITE), None));
    assert!(m.contains("required read and write access"), "{m}");
    // a grant satisfies READ; OR needs one of them, AND needs both
    grant(&mut g, &w, "com.src", "content://docs/a", R);
    // (src can now pass the URI on: the grant check also passes)
    assert!(run(&mut g, SRC, Some(CONTENT_URI_PERMISSION_READ), None).is_ok());
    assert!(run(&mut g, SRC, Some(CONTENT_URI_PERMISSION_READ_OR_WRITE), None).is_ok());
    assert!(sec(run(&mut g, SRC, Some(CONTENT_URI_PERMISSION_READ_AND_WRITE), None)).contains("required read and write access"));
    assert!(sec(run(&mut g, SRC, Some(CONTENT_URI_PERMISSION_WRITE), None)).contains("required write access"));
}

#[test]
fn require_none_records_the_content_uris_the_caller_could_not_read_for_the_launch_event() {
    let (mut g, w) = (UriGrants::new(), docs());
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/a"));
    i.set_flags(R);
    let mut e = Vec::new();
    // OWNER can read it: nothing recorded; SRC cannot (and cannot grant: the call fails but the URI was recorded first)
    let _ = g.check_grant_uri_permission_from_intent(&w, &mut e, Some(&i), OWNER, "com.tgt", 0, Some(CONTENT_URI_PERMISSION_NONE), Some(42));
    assert!(g.take_launch_content_uris(42).is_empty());
    let _ = g.check_grant_uri_permission_from_intent(&w, &mut e, Some(&i), SRC, "com.tgt", 0, Some(CONTENT_URI_PERMISSION_NONE), Some(43));
    assert_eq!(g.take_launch_content_uris(43), vec!["content://docs/a".to_string()]);
    assert!(g.take_launch_content_uris(43).is_empty(), "taken once");
}

#[test]
fn extra_stream_uris_are_subject_to_the_requirement_too() {
    let (mut g, w) = (UriGrants::new(), docs());
    let mut i = Intent::with_action("SEND");
    put_uri_extra(&mut i, EXTRA_STREAM, &u("content://docs/shared"));
    assert_eq!(extra_stream_uris(&i), vec![u("content://docs/shared")]);
    let mut e = Vec::new();
    let r = g.check_grant_uri_permission_from_intent(&w, &mut e, Some(&i), SRC, "com.tgt", 0, Some(CONTENT_URI_PERMISSION_READ), None);
    assert!(sec(r).contains("required read access to content://docs/shared"));
    // without a requirement it is fine (the data/clip are what get granted, EXTRA_STREAM only gets checked)
    assert!(g.check_grant_uri_permission_from_intent(&w, &mut e, Some(&i), SRC, "com.tgt", 0, None, None).is_ok());
    // a list of URIs
    let mut j = Intent::with_action("SEND_MULTIPLE");
    let mut b = rbabi_intent::Bundle::new();
    let mut p = rbbinder::Parcel::new();
    rbbinder::Parcelable::write_to_parcel(&u("content://docs/l1"), &mut p);
    let pv = rbabi_intent::ParcelableValue::from_bytes(u("content://docs/l1").class_name(), p.data().to_vec()).unwrap();
    b.put(EXTRA_STREAM, rbabi_intent::Value::List(vec![rbabi_intent::Value::Parcelable(pv)]));
    j.extras = Some(b);
    assert_eq!(extra_stream_uris(&j), vec![u("content://docs/l1")]);
}

#[test]
fn needed_grants_merge_only_for_the_same_target_and_flags() {
    let mut a = NeededUriGrants::new("com.tgt", TGT, R);
    a.uris.insert(gu("content://docs/1", 0));
    let mut b = NeededUriGrants::new("com.tgt", TGT, R);
    b.uris.insert(gu("content://docs/2", 0));
    assert!(a.merge(Some(b)));
    assert_eq!(a.uris.len(), 2);
    assert!(a.merge(None));
    assert!(!a.merge(Some(NeededUriGrants::new("com.other", OTHER, R))));
    assert!(!a.merge(Some(NeededUriGrants::new("com.tgt", TGT, W))));
    assert_eq!(a.uris.len(), 2);
}

#[test]
fn ignore_non_system_answers_only_to_privileged_callers() {
    let (g, w) = (UriGrants::new(), docs());
    let uri = u("content://docs/a");
    // an ordinary app gets INVALID_UID
    assert_eq!(g.check_grant_uri_permission_ignore_non_system(&w, SRC, OWNER, "com.tgt", &uri, R, 0), Ok(INVALID_UID));
    // system gets the target uid the owner's grant would need
    assert_eq!(g.check_grant_uri_permission_ignore_non_system(&w, SYSTEM_UID, OWNER, "com.tgt", &uri, R, 0), Ok(TGT));
    // INTERACT_ACROSS_USERS_FULL also qualifies
    w.grant(PERM_INTERACT_ACROSS_USERS_FULL, SRC);
    assert_eq!(g.check_grant_uri_permission_ignore_non_system(&w, SRC, OWNER, "com.tgt", &uri, R, 0), Ok(TGT));
}

#[test]
fn strengths_order_persistable_over_global_over_owned() {
    let (mut g, w) = (UriGrants::new(), docs());
    let o = g.new_owner("o");
    g.grant_uri_permission_from_owner(&w, OWNER, o, OWNER, Some("com.tgt"), Some(&u("content://docs/a")), R, 0, 0, SYSTEM_UID).unwrap();
    assert_eq!(g.find(TGT, &gu("content://docs/a", 0)).unwrap().strength(R), STRENGTH_OWNED);
    grant(&mut g, &w, "com.tgt", "content://docs/a", R);
    assert_eq!(g.find(TGT, &gu("content://docs/a", 0)).unwrap().strength(R), STRENGTH_GLOBAL);
    grant(&mut g, &w, "com.tgt", "content://docs/a", R | P);
    assert_eq!(g.find(TGT, &gu("content://docs/a", 0)).unwrap().strength(R), STRENGTH_PERSISTABLE);
    assert_eq!(g.find(TGT, &gu("content://docs/a", 0)).unwrap().strength(W), STRENGTH_NONE);
    // a persistable check needs the persistable strength
    assert!(allowed(&g, TGT, "content://docs/a", R | P));
    grant(&mut g, &w, "com.other", "content://docs/z", R);
    assert!(!allowed(&g, OTHER, "content://docs/z", R | P));
}

#[test]
fn root_always_passes_the_table_check() {
    let g = UriGrants::new();
    assert!(g.check_uri_permission_locked(&gu("content://docs/anything", 0), 0, R | W));
}
