//! The filesystem algorithms of `utils.cpp` / `libcutils fs.cpp`, written against [`Fs`]:
//! `fs_prepare_dir[_strict]`, `delete_dir_contents`, the rename-then-delete trick, `cp -R`,
//! `calculate_tree_size`, `prepare_app_cache_dir`, `get_known_users`, `collect_profiles`.
//!
//! Return conventions follow the C++ where the callers depend on them: the `delete_*` functions
//! return `0` or a negative number (`-errno` / `-1`), `fs_prepare_*` return `0` / `-1`.

use std::io;

use crate::fs::{FileType, Fs, Stat, path_name, path_parent};
use crate::ids::*;
use crate::layout::{Layout, PROFILE_EXT};

const ALL_PERMS: u32 = 0o7777;

/// `fs_prepare_path_impl` of `libcutils/fs.cpp`.
///
/// Creates the dir/file if missing (`mkdir`/`open`, then `chmod`, then `chown`). If it exists with
/// the right type: matching owner+mode is a no-op; otherwise with `allow_fixup` it is chmod/chown'ed,
/// without it a wrong owner is an error and a wrong mode only a warning.
fn prepare_path(fs: &dyn Fs, path: &str, mode: u32, uid: u32, gid: u32, allow_fixup: bool, dir: bool) -> i32 {
    match fs.lstat(path) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
            let created = if dir { fs.mkdir(path, mode) } else { fs.write_file(path, b"", 0o644) };
            if let Err(e) = created
                && e.raw_os_error() != Some(libc::EEXIST)
            {
                return -1;
            }
        }
        Err(_) => return -1,
        Ok(st) => {
            let type_ok = if dir { st.is_dir() } else { st.is_file() };
            if !type_ok {
                return -1;
            }
            let owner_match = st.uid == uid && st.gid == gid;
            let mode_match = st.mode & ALL_PERMS == mode;
            if owner_match && mode_match {
                return 0;
            }
            if !allow_fixup {
                // wrong owner: error; wrong mode: only a warning
                return if owner_match { 0 } else { -1 };
            }
        }
    }
    if fs.chmod(path, mode).is_err() {
        return -1;
    }
    if fs.chown(path, Some(uid), Some(gid)).is_err() {
        return -1;
    }
    0
}

/// `fs_prepare_dir`: create, or fix owner and mode of, a directory.
pub fn fs_prepare_dir(fs: &dyn Fs, path: &str, mode: u32, uid: u32, gid: u32) -> i32 {
    prepare_path(fs, path, mode, uid, gid, true, true)
}

/// `fs_prepare_dir_strict`: create a directory; an existing one must already be owned right (a
/// different mode is tolerated).
pub fn fs_prepare_dir_strict(fs: &dyn Fs, path: &str, mode: u32, uid: u32, gid: u32) -> i32 {
    prepare_path(fs, path, mode, uid, gid, false, true)
}

/// `fs_prepare_file_strict`.
pub fn fs_prepare_file_strict(fs: &dyn Fs, path: &str, mode: u32, uid: u32, gid: u32) -> i32 {
    prepare_path(fs, path, mode, uid, gid, false, false)
}

/// `create_dir_if_needed`: `mkdir` if missing; an existing dir must have exactly `perms`.
pub fn create_dir_if_needed(fs: &dyn Fs, path: &str, perms: u32) -> i32 {
    match fs.stat(path) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => match fs.mkdir(path, perms) {
            Ok(()) => 0,
            Err(_) => -1,
        },
        Err(_) => -1,
        Ok(st) if !st.is_dir() => -1,
        Ok(st) => {
            if st.mode & 0o777 != perms {
                -1
            } else {
                0
            }
        }
    }
}

fn neg_errno(e: &io::Error) -> i32 {
    -e.raw_os_error().unwrap_or(libc::EIO)
}

/// `_delete_dir_contents`: removes everything under `dir` (not following symlinks), continuing
/// past failures. `exclude(name, is_dir)` can keep entries.
fn delete_contents(fs: &dyn Fs, dir: &str, exclude: Option<&dyn Fn(&str, bool) -> bool>) -> i32 {
    let entries = match fs.read_dir(dir) {
        Ok(e) => e,
        Err(_) => return -1,
    };
    let mut result = 0;
    for e in entries {
        let is_dir = e.ftype == FileType::Dir;
        if let Some(x) = exclude
            && x(&e.name, is_dir)
        {
            continue;
        }
        let p = format!("{dir}/{}", e.name);
        if is_dir {
            if delete_contents(fs, &p, exclude) != 0 {
                result = -1;
            }
            if fs.rmdir(&p).is_err() {
                result = -1;
            }
        } else if fs.unlink(&p).is_err() {
            result = -1;
        }
    }
    result
}

/// `delete_dir_contents(path, also_delete_dir, exclusion, ignore_if_missing)`.
pub fn delete_dir(
    fs: &dyn Fs,
    path: &str,
    also_delete_dir: bool,
    exclude: Option<&dyn Fn(&str, bool) -> bool>,
    ignore_if_missing: bool,
) -> i32 {
    if let Err(e) = fs.read_dir(path) {
        if ignore_if_missing && e.raw_os_error() == Some(libc::ENOENT) {
            return 0;
        }
        return neg_errno(&e);
    }
    let mut res = delete_contents(fs, path, exclude);
    if also_delete_dir && fs.rmdir(path).is_err() {
        res = -1;
    }
    res
}

/// `delete_dir_contents(path)`.
pub fn delete_dir_contents(fs: &dyn Fs, path: &str, ignore_if_missing: bool) -> i32 {
    delete_dir(fs, path, false, None, ignore_if_missing)
}

/// `delete_dir_contents_and_dir(path)`.
pub fn delete_dir_contents_and_dir(fs: &dyn Fs, path: &str, ignore_if_missing: bool) -> i32 {
    delete_dir(fs, path, true, None, ignore_if_missing)
}

/// The suffix of directories renamed away before deletion.
pub const DELETED_SUFFIX: &str = "==deleted==";

/// `is_renamed_deleted_dir`.
pub fn is_renamed_deleted_dir(path: &str) -> bool {
    path.ends_with(DELETED_SUFFIX)
}

/// `rename_delete_dir_contents_and_dir`: rename `path` to `<parent>/<uuid>==deleted==` (so a
/// crash mid-delete leaves an obviously garbage dir that `cleanupInvalidPackageDirs` collects and
/// the app can be reinstalled at once), then delete that. Falls back to deleting in place when the
/// rename fails.
pub fn rename_delete_dir_contents_and_dir(fs: &dyn Fs, path: &str, ignore_if_missing: bool) -> i32 {
    let tmp = format!("{}/{}{}", path_parent(path), fs.new_uuid(), DELETED_SUFFIX);
    let target = match fs.rename(path, &tmp) {
        Ok(()) => tmp,
        Err(e) => {
            if ignore_if_missing && e.raw_os_error() == Some(libc::ENOENT) {
                return 0;
            }
            path.to_string()
        }
    };
    delete_dir(fs, &target, true, None, ignore_if_missing)
}

/// `foreach_subdir`: names of the subdirectories (only real directories).
pub fn subdirs(fs: &dyn Fs, path: &str) -> io::Result<Vec<String>> {
    Ok(fs.read_dir(path)?.into_iter().filter(|e| e.ftype == FileType::Dir).map(|e| e.name).collect())
}

/// `get_known_users`: user 0 plus the numeric directories of `<data>/user/` (uuid = volume).
pub fn get_known_users(fs: &dyn Fs, layout: &Layout, uuid: Option<&str>) -> Vec<u32> {
    let mut users = vec![0];
    let path = format!("{}/user", layout.data_path(uuid));
    if let Ok(mut names) = subdirs(fs, &path) {
        names.sort();
        for n in names {
            if let Ok(u) = n.parse::<u32>()
                && u != 0
            {
                users.push(u);
            }
        }
    }
    users
}

/// `cp -F --preserve=mode,ownership,timestamps,xattr -R -P -d from to_dir`: copies `from` into the
/// directory `to_dir` as `to_dir/<basename>`. Files at the destination are replaced, directories
/// merged. Returns `Err(errno)` of the first hard failure (after trying the rest).
pub fn copy_tree_into(fs: &dyn Fs, from: &str, to_dir: &str) -> Result<(), i32> {
    let dst = format!("{}/{}", to_dir.trim_end_matches('/'), path_name(from.trim_end_matches('/')));
    copy_node(fs, from.trim_end_matches('/'), &dst)
}

fn errno_of(e: &io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

fn copy_attrs(fs: &dyn Fs, src: &str, dst: &str, st: &Stat) {
    if !st.is_symlink() {
        let _ = fs.chmod(dst, st.mode);
    }
    let _ = fs.lchown(dst, Some(st.uid), Some(st.gid));
    // xattrs: only the ones installd cares about travel (the fs may not support any)
    for name in [
        crate::layout::XATTR_INODE_CACHE,
        crate::layout::XATTR_INODE_CODE_CACHE,
        crate::layout::XATTR_CACHE_GROUP,
        crate::layout::XATTR_CACHE_TOMBSTONE,
        crate::layout::XATTR_DEFAULT,
    ] {
        if let Ok(Some(v)) = fs.getxattr(src, name) {
            let _ = fs.setxattr(dst, name, &v);
        }
    }
    let _ = fs.set_mtime(dst, st.mtime);
}

fn copy_node(fs: &dyn Fs, src: &str, dst: &str) -> Result<(), i32> {
    let st = fs.lstat(src).map_err(|e| errno_of(&e))?;
    match st.ftype {
        FileType::Dir => {
            match fs.lstat(dst) {
                Ok(d) if d.is_dir() => {}
                Ok(_) => {
                    fs.unlink(dst).map_err(|e| errno_of(&e))?;
                    fs.mkdir(dst, 0o700).map_err(|e| errno_of(&e))?;
                }
                Err(_) => fs.mkdir(dst, 0o700).map_err(|e| errno_of(&e))?,
            }
            let mut first = Ok(());
            for e in fs.read_dir(src).map_err(|e| errno_of(&e))? {
                let r = copy_node(fs, &format!("{src}/{}", e.name), &format!("{dst}/{}", e.name));
                if first.is_ok() {
                    first = r;
                }
            }
            copy_attrs(fs, src, dst, &st);
            first
        }
        FileType::Symlink => {
            let t = fs.readlink(src).map_err(|e| errno_of(&e))?;
            let _ = fs.unlink(dst);
            fs.symlink(&t, dst).map_err(|e| errno_of(&e))?;
            copy_attrs(fs, src, dst, &st);
            Ok(())
        }
        FileType::File => {
            let data = fs.read_file(src).map_err(|e| errno_of(&e))?;
            let _ = fs.unlink(dst); // --remove-destination
            fs.write_file(dst, &data, st.mode).map_err(|e| errno_of(&e))?;
            copy_attrs(fs, src, dst, &st);
            Ok(())
        }
        FileType::Other => Ok(()),
    }
}

/// Which entries `calculate_tree_size` counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct SizeFilter {
    /// Count only entries with this gid.
    pub include_gid: Option<u32>,
    /// Skip entries with this gid.
    pub exclude_gid: Option<u32>,
    /// Skip (and do not enter) anything owned by an app uid / cache gid / shared gid.
    pub exclude_apps: bool,
}

/// `calculate_tree_size`: sum of `st_blocks * 512` over the tree (`FTS_PHYSICAL | FTS_XDEV`),
/// including the root itself. A missing root counts for 0.
pub fn calculate_tree_size(fs: &dyn Fs, path: &str, filter: SizeFilter) -> i64 {
    let Ok(root) = fs.lstat(path) else { return 0 };
    let mut total = 0;
    size_walk(fs, path, &root, root.dev, &filter, &mut total);
    total
}

fn size_walk(fs: &dyn Fs, path: &str, st: &Stat, root_dev: u64, f: &SizeFilter, total: &mut i64) {
    let user_uid = multiuser_get_app_id(st.uid);
    let user_gid = multiuser_get_app_id(st.gid);
    if f.exclude_apps
        && ((AID_APP_START..=AID_APP_END).contains(&user_uid)
            || (AID_CACHE_GID_START..=AID_CACHE_GID_END).contains(&user_gid)
            || (AID_SHARED_GID_START..=AID_SHARED_GID_END).contains(&user_gid))
    {
        return;
    }
    let counted = f.include_gid.is_none_or(|g| g == st.gid) && f.exclude_gid != Some(st.gid);
    if counted {
        *total += st.disk_bytes();
    }
    if st.is_dir() && st.dev == root_dev {
        if let Ok(entries) = fs.read_dir(path) {
            for e in entries {
                let p = format!("{path}/{}", e.name);
                if let Ok(cst) = fs.lstat(&p) {
                    size_walk(fs, &p, &cst, root_dev, f, total);
                }
            }
        }
    }
}

/// `prepare_app_cache_dir(parent, name, target_mode, uid, gid)` (utils.cpp): ensure
/// `parent/name` is owned by `uid` with group `gid` and `target_mode`; a wrong group or mode (a
/// platform upgrade moved the cache gids) is repaired recursively, a wrong uid is an error.
pub fn prepare_app_cache_dir(fs: &dyn Fs, parent: &str, name: &str, target_mode: u32, uid: u32, gid: u32) -> i32 {
    let path = format!("{parent}/{name}");
    let st = match fs.stat(&path) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
            return if fs_prepare_dir_strict(fs, &path, target_mode, uid, gid) != 0 { -1 } else { 0 };
        }
        Err(_) => return -1,
        Ok(s) => s,
    };
    let actual_mode = st.mode & 0o2777;
    if st.uid != uid {
        return -1; // mismatched uid is real trouble
    }
    if st.gid == gid && actual_mode == target_mode {
        return 0;
    }
    // Recoverable: fix mode of dirs and gid of everything under it.
    fix_cache_tree(fs, &path, &st, target_mode, gid);
    0
}

fn fix_cache_tree(fs: &dyn Fs, path: &str, st: &Stat, mode: u32, gid: u32) {
    match st.ftype {
        FileType::Dir => {
            if let Ok(entries) = fs.read_dir(path) {
                for e in entries {
                    let p = format!("{path}/{}", e.name);
                    if let Ok(c) = fs.lstat(&p) {
                        fix_cache_tree(fs, &p, &c, mode, gid);
                    }
                }
            }
            let _ = fs.chmod(path, mode);
            let _ = fs.chown(path, None, Some(gid));
        }
        FileType::File => {
            let _ = fs.chown(path, None, Some(gid));
        }
        FileType::Symlink => {
            let _ = fs.lchown(path, None, Some(gid));
        }
        FileType::Other => {}
    }
}

/// `collect_profiles`: every non-empty `*.prof` under the profiles dir, recursively.
pub fn collect_profiles(fs: &dyn Fs, layout: &Layout) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let ok = collect_profiles_in(fs, &layout.android_profiles_dir(), &mut out);
    (out, ok)
}

fn collect_profiles_in(fs: &dyn Fs, dir: &str, out: &mut Vec<String>) -> bool {
    let Ok(entries) = fs.read_dir(dir) else { return false };
    let mut ok = true;
    let mut entries = entries;
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        let p = format!("{dir}/{}", e.name);
        match e.ftype {
            FileType::File if e.name.ends_with(PROFILE_EXT) => match fs.stat(&p) {
                Ok(s) if s.size > 0 => out.push(p),
                Ok(_) => {}
                Err(_) => ok = false,
            },
            FileType::Dir => {
                if !collect_profiles_in(fs, &p, out) {
                    ok = false;
                }
            }
            _ => {}
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::MemFs;

    #[test]
    fn prepare_dir_creates_with_exact_mode_and_owner() {
        let fs = MemFs::new();
        fs.mkdir_p("/data/user/0", 0o771, 1000, 1000);
        assert_eq!(fs_prepare_dir_strict(&fs, "/data/user/0/a.b", 0o700, 10123, 10123), 0);
        assert_eq!(fs.mog("/data/user/0/a.b"), Some((0o700, 10123, 10123)));
        // setgid mode survives the umask because of the explicit chmod
        assert_eq!(fs_prepare_dir_strict(&fs, "/data/user/0/a.b/cache", 0o2771, 10123, 20123), 0);
        assert_eq!(fs.mog("/data/user/0/a.b/cache"), Some((0o2771, 10123, 20123)));
        // missing parent
        assert_eq!(fs_prepare_dir_strict(&fs, "/nope/x", 0o700, 1, 1), -1);
    }

    #[test]
    fn strict_prepare_tolerates_a_wrong_mode_but_not_a_wrong_owner() {
        let fs = MemFs::new();
        fs.mkdir_p("/d", 0o751, 10123, 10123);
        assert_eq!(fs_prepare_dir_strict(&fs, "/d", 0o700, 10123, 10123), 0);
        assert_eq!(fs.mog("/d"), Some((0o751, 10123, 10123)), "mode left alone");
        assert_eq!(fs_prepare_dir_strict(&fs, "/d", 0o700, 10124, 10124), -1);
        assert_eq!(fs.mog("/d"), Some((0o751, 10123, 10123)), "owner left alone");
        // the non-strict version fixes both
        assert_eq!(fs_prepare_dir(&fs, "/d", 0o700, 10124, 10124), 0);
        assert_eq!(fs.mog("/d"), Some((0o700, 10124, 10124)));
        // a file where a dir is expected
        fs.put_file("/f", b"", 0o600, 0, 0, 1);
        assert_eq!(fs_prepare_dir(&fs, "/f", 0o700, 0, 0), -1);
    }

    #[test]
    fn prepare_file_strict_creates_a_file() {
        let fs = MemFs::new();
        fs.mkdir_p("/p", 0o700, 0, 0);
        assert_eq!(fs_prepare_file_strict(&fs, "/p/primary.prof", 0o600, 10123, 10123), 0);
        let s = fs.get("/p/primary.prof").unwrap();
        assert!(s.is_file());
        assert_eq!((s.mode, s.uid, s.gid), (0o600, 10123, 10123));
    }

    #[test]
    fn create_dir_if_needed_requires_exact_perms() {
        let fs = MemFs::new();
        assert_eq!(create_dir_if_needed(&fs, "/d", 0o700), 0);
        assert!(fs.exists("/d"));
        fs.chmod("/d", 0o700).unwrap();
        assert_eq!(create_dir_if_needed(&fs, "/d", 0o700), 0);
        assert_eq!(create_dir_if_needed(&fs, "/d", 0o751), -1);
        fs.put_file("/f", b"", 0o600, 0, 0, 1);
        assert_eq!(create_dir_if_needed(&fs, "/f", 0o700), -1);
    }

    fn tree(fs: &MemFs) {
        fs.mkdir_p("/t/a/b", 0o755, 0, 0);
        fs.put_file("/t/a/b/f1", b"1", 0o644, 0, 0, 1);
        fs.put_file("/t/a/f2", b"2", 0o644, 0, 0, 1);
        fs.put_symlink("/t/a/l", "/etc");
        fs.put_file("/t/top", b"3", 0o644, 0, 0, 1);
    }

    #[test]
    fn delete_contents_keeps_the_dir_and_does_not_follow_symlinks() {
        let fs = MemFs::new();
        tree(&fs);
        fs.put_file("/etc/passwd", b"x", 0o644, 0, 0, 1);
        assert_eq!(delete_dir_contents(&fs, "/t", false), 0);
        assert!(fs.exists("/t"));
        assert!(fs.list("/t").is_empty());
        assert!(fs.exists("/etc/passwd"));
        assert_eq!(delete_dir_contents_and_dir(&fs, "/t", false), 0);
        assert!(!fs.exists("/t"));
    }

    #[test]
    fn delete_missing_dir() {
        let fs = MemFs::new();
        assert_eq!(delete_dir_contents(&fs, "/nope", true), 0);
        assert_eq!(delete_dir_contents(&fs, "/nope", false), -libc::ENOENT);
        assert_eq!(delete_dir_contents_and_dir(&fs, "/nope", true), 0);
    }

    #[test]
    fn delete_with_exclusion_predicate() {
        let fs = MemFs::new();
        tree(&fs);
        let keep_top = |n: &str, _d: bool| n == "top";
        assert_eq!(delete_dir(&fs, "/t", false, Some(&keep_top), false), 0);
        assert_eq!(fs.list("/t"), vec!["top"]);
    }

    #[test]
    fn rename_delete_leaves_no_trace_and_uses_the_deleted_suffix() {
        let fs = MemFs::new();
        fs.mkdir_p("/data/user/0", 0o771, 1000, 1000);
        fs.mkdir_p("/data/user/0/a.b/cache", 0o2771, 10123, 20123);
        fs.put_file("/data/user/0/a.b/cache/x", b"x", 0o600, 10123, 20123, 1);
        fs.clear_ops();
        assert_eq!(rename_delete_dir_contents_and_dir(&fs, "/data/user/0/a.b", true), 0);
        assert!(fs.list("/data/user/0").is_empty());
        let ops = fs.ops();
        assert!(ops[0].starts_with("rename /data/user/0/a.b /data/user/0/"), "{ops:?}");
        assert!(ops[0].ends_with("==deleted=="), "{ops:?}");
        // missing is fine
        assert_eq!(rename_delete_dir_contents_and_dir(&fs, "/data/user/0/gone", true), 0);
        assert!(is_renamed_deleted_dir("x/1234==deleted=="));
        assert!(!is_renamed_deleted_dir("x/1234"));
    }

    #[test]
    fn known_users() {
        let fs = MemFs::new();
        let l = Layout::new("/data");
        assert_eq!(get_known_users(&fs, &l, None), vec![0]);
        fs.mkdir_p("/data/user/0", 0o771, 0, 0);
        fs.mkdir_p("/data/user/10", 0o771, 0, 0);
        fs.mkdir_p("/data/user/11", 0o771, 0, 0);
        fs.mkdir_p("/data/user/abc", 0o771, 0, 0);
        fs.put_file("/data/user/12", b"", 0o600, 0, 0, 1);
        assert_eq!(get_known_users(&fs, &l, None), vec![0, 10, 11]);
        assert_eq!(get_known_users(&fs, &l, Some("U")), vec![0]);
    }

    #[test]
    fn copy_tree_preserves_mode_owner_times_and_symlinks() {
        let fs = MemFs::new();
        fs.mkdir_p("/src/app/sub", 0o2771, 10123, 20123);
        fs.put_file("/src/app/sub/f", b"data", 0o640, 10123, 10123, 777);
        fs.put_symlink("/src/app/l", "sub/f");
        fs.setxattr("/src/app", "user.inode_cache", &[9]).unwrap();
        fs.mkdir_p("/dst", 0o771, 1000, 1000);
        // an existing destination file is replaced
        fs.put_file("/dst/app/sub/f", b"old-old-old", 0o600, 0, 0, 5);
        assert_eq!(copy_tree_into(&fs, "/src/app", "/dst"), Ok(()));
        assert_eq!(fs.mog("/dst/app/sub"), Some((0o2771, 10123, 20123)));
        assert_eq!(fs.mog("/dst/app/sub/f"), Some((0o640, 10123, 10123)));
        assert_eq!(fs.contents("/dst/app/sub/f").unwrap(), b"data");
        assert_eq!(fs.get("/dst/app/sub/f").unwrap().mtime, 777);
        assert_eq!(fs.readlink("/dst/app/l").unwrap(), "sub/f");
        assert_eq!(fs.getxattr("/dst/app", "user.inode_cache").unwrap(), Some(vec![9]));
        assert!(fs.exists("/src/app/sub/f"), "source untouched");
        assert_eq!(copy_tree_into(&fs, "/nope", "/dst"), Err(libc::ENOENT));
    }

    #[test]
    fn tree_size_counts_blocks_with_filters() {
        let fs = MemFs::new();
        fs.mkdir_p("/t", 0o755, 0, 0); // 4096
        fs.put_sized("/t/a", 5000, 0o644, 10123, 10123, 1); // 8192
        fs.put_sized("/t/b", 10, 0o644, 10123, 20123, 1); // 4096
        fs.mkdir_p("/t/d", 0o755, 1000, 1000); // 4096
        fs.put_sized("/t/d/c", 1, 0o644, 1000, 1000, 1); // 4096
        let all = calculate_tree_size(&fs, "/t", SizeFilter::default());
        assert_eq!(all, 4096 + 8192 + 4096 + 4096 + 4096);
        let only_cache = calculate_tree_size(&fs, "/t", SizeFilter { include_gid: Some(20123), ..Default::default() });
        assert_eq!(only_cache, 4096);
        let no_cache = calculate_tree_size(&fs, "/t", SizeFilter { exclude_gid: Some(20123), ..Default::default() });
        assert_eq!(no_cache, all - 4096);
        // exclude_apps skips what apps own (a, b: app uid / cache gid)
        let sys = calculate_tree_size(&fs, "/t", SizeFilter { exclude_apps: true, ..Default::default() });
        assert_eq!(sys, 4096 + 4096 + 4096);
        assert_eq!(calculate_tree_size(&fs, "/missing", SizeFilter::default()), 0);
    }

    #[test]
    fn app_cache_dir_is_created_fixed_or_refused() {
        let fs = MemFs::new();
        fs.mkdir_p("/p", 0o700, 10123, 10123);
        // creation
        assert_eq!(prepare_app_cache_dir(&fs, "/p", "cache", 0o2771, 10123, 20123), 0);
        assert_eq!(fs.mog("/p/cache"), Some((0o2771, 10123, 20123)));
        // already right: no operations
        fs.clear_ops();
        assert_eq!(prepare_app_cache_dir(&fs, "/p", "cache", 0o2771, 10123, 20123), 0);
        assert!(fs.ops().is_empty());
        // wrong group (old platform: gid == uid), recoverable, fixes the whole tree
        fs.mkdir_p("/p/code_cache/sub", 0o771, 10123, 10123);
        fs.chown("/p/code_cache", Some(10123), Some(10123)).unwrap();
        fs.put_file("/p/code_cache/sub/f", b"x", 0o600, 10123, 10123, 1);
        assert_eq!(prepare_app_cache_dir(&fs, "/p", "code_cache", 0o2771, 10123, 20123), 0);
        assert_eq!(fs.mog("/p/code_cache"), Some((0o2771, 10123, 20123)));
        assert_eq!(fs.mog("/p/code_cache/sub"), Some((0o2771, 10123, 20123)));
        assert_eq!(fs.mog("/p/code_cache/sub/f"), Some((0o600, 10123, 20123)));
        // wrong uid: refused
        fs.mkdir_p("/p/other", 0o2771, 999, 20123);
        assert_eq!(prepare_app_cache_dir(&fs, "/p", "other", 0o2771, 10123, 20123), -1);
    }

    #[test]
    fn collect_profiles_finds_non_empty_prof_files() {
        let fs = MemFs::new();
        let l = Layout::new("/data");
        fs.put_file("/data/misc/profiles/cur/0/a.b/primary.prof", b"x", 0o600, 10123, 10123, 1);
        fs.put_file("/data/misc/profiles/cur/0/c.d/primary.prof", b"", 0o600, 10124, 10124, 1);
        fs.put_file("/data/misc/profiles/ref/a.b/primary.prof", b"yy", 0o640, 1000, 50123, 1);
        fs.put_file("/data/misc/profiles/ref/a.b/primary.prof.snapshot", b"zz", 0o600, 1000, 1000, 1);
        let (v, ok) = collect_profiles(&fs, &l);
        assert!(ok);
        assert_eq!(
            v,
            vec![
                "/data/misc/profiles/cur/0/a.b/primary.prof".to_string(),
                "/data/misc/profiles/ref/a.b/primary.prof".to_string()
            ]
        );
        assert!(!collect_profiles(&MemFs::new(), &l).1);
    }
}
