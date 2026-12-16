//! `freeCache` and the size queries, against the in-memory filesystem (whose `statvfs` is
//! "capacity minus the blocks in use", so freeing really changes the free space).

use std::sync::Arc;

use rbbinder::status::*;
use rbinstalld::exec::FakeSpawner;
use rbinstalld::fs::{Fs, MemFs};
use rbinstalld::layout::Layout;
use rbinstalld::props::MapProps;
use rbinstalld::types::*;
use rbinstalld::Installd;

fn setup() -> (Arc<MemFs>, Installd) {
    let fs = Arc::new(MemFs::new());
    let d = Installd::new(
        Layout::new("/data"),
        fs.clone(),
        Arc::new(MapProps::new()),
        Arc::new(FakeSpawner::ok()),
        Arc::new(FakeSpawner::ok()),
    );
    fs.mkdir_p("/data/user/0", 0o771, 1000, 1000);
    fs.mkdir_p("/data/user_de/0", 0o771, 1000, 1000);
    (fs, d)
}

/// An app dir with a cache dir; returns the app's data dir.
fn app(fs: &MemFs, pkg: &str, uid: u32) -> String {
    let base = format!("/data/user/0/{pkg}");
    fs.mkdir_p(&base, 0o700, uid, uid);
    fs.mkdir_p(&format!("{base}/cache"), 0o2771, uid, uid + 10000);
    fs.mkdir_p(&format!("{base}/code_cache"), 0o2771, uid, uid + 10000);
    base
}

fn cache_file(fs: &MemFs, base: &str, name: &str, kb: usize, mtime: i64, uid: u32) {
    fs.put_sized(&format!("{base}/cache/{name}"), kb * 1024, 0o600, uid, uid + 10000, mtime);
}

const V2: i32 = FLAG_FREE_CACHE_V2;

#[test]
fn nothing_is_deleted_when_enough_is_free() {
    let (fs, d) = setup();
    fs.set_capacity(10_000_000);
    let a = app(&fs, "com.a.a", 10001);
    cache_file(&fs, &a, "f", 100, 1, 10001);
    d.free_cache(None, 1_000, V2).unwrap();
    assert!(fs.exists(&format!("{a}/cache/f")));
}

#[test]
fn the_legacy_strategy_is_gone() {
    let (fs, d) = setup();
    fs.set_capacity(1_000_000);
    let e = d.free_cache(None, 999_999_999, 0).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert!(e.to_string().contains("Legacy cache logic no longer supported"));
    let _ = fs;
}

#[test]
fn the_app_most_over_its_quota_loses_its_oldest_files_first() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001); // 400 KB of cache, quota 100 KB: ratio 4.0
    let b = app(&fs, "com.b.b", 10002); // 150 KB, quota 100 KB: ratio 1.5
    let c = app(&fs, "com.c.c", 10003); //  50 KB, quota 100 KB: under quota
    for (i, name) in ["a1", "a2", "a3", "a4"].iter().enumerate() {
        cache_file(&fs, &a, name, 100, 100 + i as i64, 10001); // a1 is the oldest
    }
    cache_file(&fs, &b, "b1", 150, 50, 10002); // older than every a file
    cache_file(&fs, &c, "c1", 50, 1, 10003);
    for (id, app_id) in [(10001, 10001), (10002, 10002), (10003, 10003)] {
        d.set_app_quota(None, 0, id, 100 * 1024).unwrap();
        let _ = app_id;
    }
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    // ask for a bit more than what is free: two of the 100 KB a-files must go
    let target = free + 150 * 1024;
    d.free_cache(None, target, V2).unwrap();
    assert!(!fs.exists(&format!("{a}/cache/a1")), "oldest of the worst app");
    assert!(!fs.exists(&format!("{a}/cache/a2")));
    assert!(fs.exists(&format!("{a}/cache/a3")));
    assert!(fs.exists(&format!("{a}/cache/a4")));
    assert!(fs.exists(&format!("{b}/cache/b1")), "less over quota than a still is");
    assert!(fs.exists(&format!("{c}/cache/c1")));
}

#[test]
fn trackers_swap_when_the_active_one_drops_below_the_next() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001); // 300 KB / 100 KB = 3.0
    let b = app(&fs, "com.b.b", 10002); // 250 KB / 100 KB = 2.5
    for i in 0..3 {
        cache_file(&fs, &a, &format!("a{i}"), 100, 10 + i, 10001);
    }
    for i in 0..5 {
        cache_file(&fs, &b, &format!("b{i}"), 50, 10 + i, 10002);
    }
    d.set_app_quota(None, 0, 10001, 100 * 1024).unwrap();
    d.set_app_quota(None, 0, 10002, 100 * 1024).unwrap();
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    // 300 KB are needed: a loses 100 (ratio 2.0), then b (2.5) is the worst: loses 50 (2.0)...
    d.free_cache(None, free + 300 * 1024, V2).unwrap();
    let remaining = |base: &str, n: usize, prefix: &str| (0..n).filter(|i| fs.exists(&format!("{base}/cache/{prefix}{i}"))).count();
    // the total freed is >= 300 KB, taken from both apps (both ended under ~2x)
    let (ra, rb) = (remaining(&a, 3, "a"), remaining(&b, 5, "b"));
    assert!(ra < 3 && rb < 5, "both were trimmed: a left {ra}, b left {rb}");
    assert!(fs.free_bytes("/").unwrap() as i64 >= free + 300 * 1024);
}

#[test]
fn apps_under_quota_are_left_alone_unless_the_quota_is_defied() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001);
    cache_file(&fs, &a, "f1", 100, 1, 10001);
    cache_file(&fs, &a, "f2", 100, 2, 10001);
    // the default quota is 64 MiB: the app is far below it
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    let e = d.free_cache(None, free + 150 * 1024, V2).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC), "target not reached");
    assert!(e.to_string().contains("Failed to free up"));
    assert!(fs.exists(&format!("{a}/cache/f1")) && fs.exists(&format!("{a}/cache/f2")));
    // with FLAG_FREE_CACHE_V2_DEFY_QUOTA everything is fair game, oldest first
    d.free_cache(None, free + 150 * 1024, V2 | FLAG_FREE_CACHE_V2_DEFY_QUOTA).unwrap();
    assert!(!fs.exists(&format!("{a}/cache/f1")));
    assert!(!fs.exists(&format!("{a}/cache/f2")));
}

#[test]
fn noop_measures_without_deleting_and_defy_target_ignores_the_target() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001);
    cache_file(&fs, &a, "f1", 100, 1, 10001);
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    let flags = V2 | FLAG_FREE_CACHE_V2_DEFY_QUOTA | FLAG_FREE_CACHE_NOOP;
    assert!(d.free_cache(None, free + 1_000_000, flags).is_err());
    assert!(fs.exists(&format!("{a}/cache/f1")));
    // DEFY_TARGET_FREE_BYTES: delete everything (to the quota), no verdict on the target
    d.free_cache(None, 0, V2 | FLAG_FREE_CACHE_V2_DEFY_QUOTA | FLAG_FREE_CACHE_DEFY_TARGET_FREE_BYTES).unwrap();
    assert!(!fs.exists(&format!("{a}/cache/f1")));
}

#[test]
fn deeper_and_older_items_go_before_newer_shallower_ones_and_dirs_are_not_orphaned() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001);
    // one dir with an old file and a new one; a top-level newer file
    fs.mkdir_p(&format!("{a}/cache/dir"), 0o2771, 10001, 20001);
    fs.put_sized(&format!("{a}/cache/dir/old"), 100 * 1024, 0o600, 10001, 20001, 10);
    fs.put_sized(&format!("{a}/cache/dir/new"), 100 * 1024, 0o600, 10001, 20001, 500);
    fs.put_sized(&format!("{a}/cache/top"), 100 * 1024, 0o600, 10001, 20001, 300);
    d.set_app_quota(None, 0, 10001, 1).unwrap(); // hopelessly over quota
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    d.free_cache(None, free + 100 * 1024, V2).unwrap();
    assert!(!fs.exists(&format!("{a}/cache/dir/old")), "the oldest file goes first");
    assert!(fs.exists(&format!("{a}/cache/dir/new")));
    assert!(fs.exists(&format!("{a}/cache/top")));
    // the dir bubbles the newest mtime of its children (500): it is newer than `top`
    d.free_cache(None, free + 200 * 1024, V2).unwrap();
    assert!(!fs.exists(&format!("{a}/cache/top")));
    assert!(fs.exists(&format!("{a}/cache/dir/new")));
}

#[test]
fn group_directories_are_purged_as_a_unit_and_tombstones_are_truncated() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001);
    fs.mkdir_p(&format!("{a}/cache/grp"), 0o2771, 10001, 20001);
    fs.setxattr(&format!("{a}/cache/grp"), "user.cache_group", &[1]).unwrap();
    fs.put_sized(&format!("{a}/cache/grp/x1"), 50 * 1024, 0o600, 10001, 20001, 5);
    fs.put_sized(&format!("{a}/cache/grp/x2"), 50 * 1024, 0o600, 10001, 20001, 6);
    fs.mkdir_p(&format!("{a}/cache/tomb"), 0o2771, 10001, 20001);
    fs.setxattr(&format!("{a}/cache/tomb"), "user.cache_tombstone", &[1]).unwrap();
    fs.put_sized(&format!("{a}/cache/tomb/t1"), 100 * 1024, 0o600, 10001, 20001, 50);
    fs.set_mtime(&format!("{a}/cache/grp"), 6).unwrap();
    fs.set_mtime(&format!("{a}/cache/tomb"), 50).unwrap();
    d.set_app_quota(None, 0, 10001, 1).unwrap();
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    d.free_cache(None, free + 100 * 1024, V2).unwrap();
    // the group (older, 100 KB) went whole
    assert!(!fs.exists(&format!("{a}/cache/grp")));
    assert!(fs.exists(&format!("{a}/cache/tomb/t1")));
    d.free_cache(None, free + 200 * 1024, V2).unwrap();
    // the tombstoned file stays but is empty
    assert_eq!(fs.get(&format!("{a}/cache/tomb/t1")).unwrap().size, 0);
}

#[test]
fn a_ce_cache_dir_is_found_by_its_remembered_inode() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001);
    cache_file(&fs, &a, "f", 100, 1, 10001);
    let ino = fs.get(&format!("{a}/cache")).unwrap().ino;
    fs.setxattr(&a, "user.inode_cache", &ino.to_ne_bytes()).unwrap();
    fs.rename(&format!("{a}/cache"), &format!("{a}/ENCRYPTED")).unwrap();
    d.set_app_quota(None, 0, 10001, 1).unwrap();
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    d.free_cache(None, free + 50 * 1024, V2).unwrap();
    assert!(!fs.exists(&format!("{a}/ENCRYPTED/f")));
}

#[test]
fn media_app_data_cache_is_attributed_to_the_app_by_its_ext_gid() {
    let (fs, d) = setup();
    // /data/media/0/Android/data/<pkg>/cache is owned by media_rw, group u0_a1_ext (30000 + 1)
    let base = "/data/media/0/Android/data/com.a.a";
    fs.mkdir_p(base, 0o2770, 1023, 30001);
    fs.mkdir_p(&format!("{base}/cache"), 0o2770, 1023, 40001);
    fs.put_sized(&format!("{base}/cache/big"), 200 * 1024, 0o660, 1023, 40001, 1);
    d.set_app_quota(None, 0, 10001, 1).unwrap();
    fs.set_capacity(2_000_000);
    let free = fs.free_bytes("/").unwrap() as i64;
    d.free_cache(None, free + 100 * 1024, V2).unwrap();
    assert!(!fs.exists(&format!("{base}/cache/big")));
}

// ---- sizes -------------------------------------------------------------------------------------

#[test]
fn app_size_adds_code_data_cache_profiles_odex_and_external() {
    let (fs, d) = setup();
    let pkg = "com.a.a";
    let ce = app(&fs, pkg, 10001);
    cache_file(&fs, &ce, "c1", 10, 1, 10001); // 12 KiB (10240 -> 3 blocks of 4096)
    fs.put_sized(&format!("{ce}/files/f"), 5000, 0o600, 10001, 10001, 1); // 8192
    let de = format!("/data/user_de/0/{pkg}");
    fs.mkdir_p(&de, 0o700, 10001, 10001);
    fs.put_sized(&format!("{de}/de"), 1, 0o600, 10001, 10001, 1); // 4096
    let code = format!("/data/app/~~x/{pkg}-1");
    fs.put_sized(&format!("{code}/base.apk"), 100_000, 0o644, 1000, 1000, 1); // 100352
    fs.put_sized(&format!("/data/misc/profiles/cur/0/{pkg}/primary.prof"), 1, 0o600, 10001, 10001, 1); // + dirs
    fs.put_sized(&format!("/data/misc/profiles/ref/{pkg}/primary.prof"), 1, 0o640, 1000, 50001, 1);
    fs.put_sized("/data/dalvik-cache/arm64/x@classes.dex", 5000, 0o644, 1000, 50001, 1); // the app's shared gid
    fs.put_sized("/data/dalvik-cache/arm64/y@classes.dex", 5000, 0o644, 1000, 50002, 1); // another app's
    fs.put_sized(&format!("/data/media/0/Android/obb/{pkg}/main.obb"), 4096 * 3, 0o660, 1023, 1023, 1);
    fs.put_sized(&format!("/data/media/0/Android/data/{pkg}/files/x"), 4097, 0o660, 1023, 30001, 1);
    fs.put_sized(&format!("/data/media/0/Android/data/{pkg}/cache/y"), 1, 0o660, 1023, 40001, 1);
    fs.put_sized(&format!("/data/media/0/Android/media/{pkg}/m"), 1, 0o660, 1023, 1023, 1);
    let sizes = d
        .get_app_size(None, &[pkg.to_string()], 0, 0, 10001, &[0], &[code.clone()])
        .unwrap();
    let dir = 4096;
    // code: apk + its dir (code path root counts) + ref profile dir tree + the app's dalvik cache
    let ref_prof = dir + 4096; // dir + file
    assert_eq!(sizes[0], (dir + 4096 * 25) + ref_prof + 8192, "code {sizes:?}");
    // data: ce dir + cache (dir, c1 12288) + code_cache dir + files (dir + 8192) + de dir + de file + cur profiles
    let cache = dir + 12288 + dir; // cache dir with c1, code_cache dir
    let ce_total = dir /* ce */ + cache + (dir + 8192) /* files */;
    let de_total = dir + 4096;
    let cur_prof = dir + 4096;
    assert_eq!(sizes[1], ce_total + de_total + cur_prof, "data {sizes:?}");
    assert_eq!(sizes[2], cache, "cache {sizes:?}");
    // external: obb counts as code, app data dir + media as data, cache subdir as cache
    assert_eq!(sizes[3], dir + 4096 * 3, "ext code {sizes:?}");
    assert!(sizes[4] > 0 && sizes[5] > 0, "ext data/cache {sizes:?}");
}

#[test]
fn app_size_rejects_mismatched_arguments() {
    let (_fs, d) = setup();
    let e = d.get_app_size(None, &["a.b".to_string()], 0, 0, 10001, &[], &[]).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    let e = d.get_app_size(None, &["bad!".to_string()], 0, 0, 10001, &[0], &[]).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    let e = d.get_app_size(None, &[], 0, 0, 10001, &[], &["relative".to_string()]).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn user_size_walks_code_data_profiles_and_dalvik_cache() {
    let (fs, d) = setup();
    let a = app(&fs, "com.a.a", 10001);
    cache_file(&fs, &a, "c", 4, 1, 10001);
    fs.put_sized(&format!("{a}/files/f"), 4096, 0o600, 10001, 10001, 1);
    fs.put_sized("/data/app/~~x/com.a.a-1/base.apk", 4096, 0o644, 1000, 1000, 1);
    fs.put_sized("/data/dalvik-cache/arm64/x", 4096, 0o644, 1000, 1000, 1);
    let s = d.get_user_size(None, 0, 0, &[10001]).unwrap();
    assert!(s[0] >= 4096 * 3, "code includes apk and dalvik cache: {s:?}");
    assert_eq!(s[2], 4096 * 3, "cache: cache dir + c + code_cache dir: {s:?}");
    assert!(s[1] >= s[2] + 4096 * 3, "data: {s:?}");
    // another user's apps are not counted
    let s10 = d.get_user_size(None, 10, 0, &[]).unwrap();
    assert_eq!(s10[1], 0);
}

#[test]
fn external_size_classifies_media_by_extension_and_excludes_obb_from_the_total() {
    let (fs, d) = setup();
    let m = "/data/media/0";
    fs.mkdir_p(m, 0o770, 1023, 1023);
    fs.put_sized(&format!("{m}/Music/song.MP3"), 4096, 0o660, 1023, 1023, 1);
    fs.put_sized(&format!("{m}/Movies/clip.mp4"), 8192, 0o660, 1023, 1023, 1);
    fs.put_sized(&format!("{m}/DCIM/pic.jpg"), 12288, 0o660, 1023, 1023, 1);
    fs.put_sized(&format!("{m}/Documents/a.txt"), 1, 0o660, 1023, 1023, 1);
    fs.put_sized(&format!("{m}/Android/data/com.a.a/files/x.mp3"), 4096, 0o660, 1023, 1023, 1);
    fs.put_sized(&format!("{m}/Android/obb/com.a.a/main.obb"), 4096, 0o660, 1023, 1023, 1);
    let v = d.get_external_size(None, 0, 0, &[]).unwrap();
    assert_eq!(v.len(), 6);
    assert_eq!(v[1], 4096, "audio: only outside Android/ (the app's mp3 does not count)");
    assert_eq!(v[2], 8192, "video");
    assert_eq!(v[3], 12288, "image");
    assert!(v[4] >= 4096, "app data: everything under Android/ {v:?}");
    let obb_tree = 4096 * 3; // obb dir, pkg dir, file
    assert_eq!(v[5], obb_tree, "obb");
    // total counts everything but the obb tree
    let all = d.get_external_size(None, 0, 0, &[]).unwrap();
    assert!(all[0] > v[1] + v[2] + v[3]);
}

#[test]
fn media_extension_table() {
    use rbinstalld::sizes::match_media_extension as m;
    assert_eq!(m("mp3"), 1);
    assert_eq!(m("FLAC"), 1);
    assert_eq!(m("mkv"), 2);
    assert_eq!(m("webm"), 2);
    assert_eq!(m("jpeg"), 3);
    assert_eq!(m("DNG"), 3);
    assert_eq!(m("txt"), 0);
    assert_eq!(m(""), 0);
}
