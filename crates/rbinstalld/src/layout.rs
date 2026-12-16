//! The on-disk layout installd manages, as pure functions over a configurable data root.
//!
//! Sources (android16-qpr2-release): `frameworks/native/cmds/installd/utils.cpp`
//! (`create_data_*_path`, `create_*_profile_path`), `globals.cpp` (the `android_*_dir` globals),
//! `dexopt.cpp` (`calculate_oat_file_path_default`, `create_cache_path_default`,
//! `replace_file_extension`), `InstalldNativeService.cpp` (`createAppDataLocked`: modes and gids).
//!
//! Nothing here touches the filesystem. The one place where installd probes it (the legacy
//! `/data/data` directory of user 0) takes the probe result as an argument.

use crate::ids::*;

/// `PKG_PATH_MAX` (installd_constants.h): longest path installd builds.
pub const PKG_PATH_MAX: usize = 1024;
/// `DALVIK_CACHE_POSTFIX`.
pub const DALVIK_CACHE_POSTFIX: &str = "@classes.dex";

/// The uuid unit tests use (`InstalldNativeService.cpp: kTestUuid`).
pub const TEST_UUID: &str = "TEST";

/// Extended attributes installd keeps on app data dirs (utils.h).
pub const XATTR_INODE_CACHE: &str = "user.inode_cache";
pub const XATTR_INODE_CODE_CACHE: &str = "user.inode_code_cache";
pub const XATTR_CACHE_GROUP: &str = "user.cache_group";
pub const XATTR_CACHE_TOMBSTONE: &str = "user.cache_tombstone";
pub const XATTR_DEFAULT: &str = "user.default";

pub const PROFILE_EXT: &str = ".prof";
pub const CURRENT_PROFILE_EXT: &str = ".cur";
pub const SNAPSHOT_PROFILE_EXT: &str = ".snapshot";

/// Mode of the per-app `cache` / `code_cache` dirs: setgid, `rwxrwx--x`.
pub const CACHE_DIR_MODE: u32 = 0o2771;

/// The roots every path is built from. `Layout::new("/data")` is the device layout; tests use a
/// temporary directory as `data`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// `ANDROID_DATA`, without a trailing slash.
    pub data: String,
    /// `ANDROID_ROOT`, without a trailing slash.
    pub android_root: String,
    /// Where adopted storage volumes are mounted (`/mnt/expand`).
    pub expand: String,
    /// `ASEC_MOUNTPOINT` ("" = none).
    pub asec: String,
    /// `/data_mirror` (app data isolation mirrors).
    pub mirror: String,
    /// `ro.debuggable`: the `TEST` volume uuid maps to `<data>/local/tmp`.
    pub allow_test_uuid: bool,
}

impl Layout {
    pub fn new(data_root: &str) -> Layout {
        Layout {
            data: data_root.trim_end_matches('/').to_string(),
            android_root: "/system".into(),
            expand: "/mnt/expand".into(),
            asec: String::new(),
            mirror: "/data_mirror".into(),
            allow_test_uuid: true,
        }
    }

    // -- the globals of globals.cpp (with trailing slash, like `android_*_dir`)

    pub fn android_data_dir(&self) -> String {
        format!("{}/", self.data)
    }
    pub fn android_app_dir(&self) -> String {
        format!("{}/app/", self.data)
    }
    pub fn android_app_private_dir(&self) -> String {
        format!("{}/app-private/", self.data)
    }
    pub fn android_app_ephemeral_dir(&self) -> String {
        format!("{}/app-ephemeral/", self.data)
    }
    pub fn android_app_lib_dir(&self) -> String {
        format!("{}/app-lib/", self.data)
    }
    pub fn android_staging_dir(&self) -> String {
        format!("{}/app-staging/", self.data)
    }
    pub fn android_media_dir(&self) -> String {
        format!("{}/media/", self.data)
    }
    pub fn android_profiles_dir(&self) -> String {
        format!("{}/misc/profiles", self.data)
    }
    fn mnt_expand_dir(&self) -> String {
        format!("{}/", self.expand.trim_end_matches('/'))
    }
    fn asec_dir(&self) -> String {
        if self.asec.is_empty() { String::new() } else { format!("{}/", self.asec.trim_end_matches('/')) }
    }
    /// `android_system_dirs`: where system apks live (validate_system_app_path).
    pub fn android_system_dirs(&self) -> Vec<String> {
        let root = self.android_root.trim_end_matches('/');
        vec![format!("{root}/app/"), format!("{root}/priv-app/"), "/vendor/app/".into(), "/oem/app/".into()]
    }

    // -- volumes

    /// `create_data_path`: `/data` for the internal volume, `/mnt/expand/<uuid>` for an adopted
    /// one, `<data>/local/tmp` for `TEST`. A malformed uuid maps to a path that cannot exist
    /// (installd `CHECK`-aborts instead; the binder layer rejects such uuids before this).
    pub fn data_path(&self, uuid: Option<&str>) -> String {
        match uuid {
            None => self.data.clone(),
            Some(TEST_UUID) if self.allow_test_uuid => format!("{}/local/tmp", self.data),
            Some(u) if crate::validate::is_valid_filename(u) => {
                format!("{}/{}", self.expand.trim_end_matches('/'), u)
            }
            Some(_) => format!("{}/.invalid-uuid", self.expand.trim_end_matches('/')),
        }
    }

    /// `create_data_app_path`.
    pub fn data_app_path(&self, uuid: Option<&str>) -> String {
        format!("{}/app", self.data_path(uuid))
    }

    /// `create_data_user_ce_path`. `legacy_data_data` is "`<data>/data` exists and is a real
    /// directory (not a symlink)": installd's `lstat(/data/data)` probe; only honoured for user 0 of
    /// the internal volume.
    pub fn user_ce_path(&self, uuid: Option<&str>, user: u32, legacy_data_data: bool) -> String {
        let data = self.data_path(uuid);
        if uuid.is_none() && user == 0 && legacy_data_data {
            return format!("{data}/data");
        }
        format!("{data}/user/{user}")
    }

    /// `create_data_user_de_path`.
    pub fn user_de_path(&self, uuid: Option<&str>, user: u32) -> String {
        format!("{}/user_de/{}", self.data_path(uuid), user)
    }

    /// `create_data_user_ce_package_path`.
    pub fn user_ce_package_path(&self, uuid: Option<&str>, user: u32, pkg: &str, legacy: bool) -> String {
        format!("{}/{}", self.user_ce_path(uuid, user, legacy), pkg)
    }

    /// `create_data_user_ce_package_path_as_user_link`: always the `.../user/<id>/...` spelling.
    pub fn user_ce_package_path_as_user_link(&self, uuid: Option<&str>, user: u32, pkg: &str) -> String {
        format!("{}/user/{}/{}", self.data_path(uuid), user, pkg)
    }

    /// `create_data_user_de_package_path`.
    pub fn user_de_package_path(&self, uuid: Option<&str>, user: u32, pkg: &str) -> String {
        format!("{}/{}", self.user_de_path(uuid, user), pkg)
    }

    /// `/data/misc_{ce,de}/<user>/sdksandbox`.
    pub fn sdk_sandbox_path(&self, uuid: Option<&str>, ce: bool, user: u32) -> String {
        let d = self.data_path(uuid);
        if ce { format!("{d}/misc_ce/{user}/sdksandbox") } else { format!("{d}/misc_de/{user}/sdksandbox") }
    }
    pub fn sdk_sandbox_package_path(&self, uuid: Option<&str>, ce: bool, user: u32, pkg: &str) -> String {
        format!("{}/{}", self.sdk_sandbox_path(uuid, ce, user), pkg)
    }
    pub fn sdk_sandbox_sdk_path(&self, uuid: Option<&str>, ce: bool, user: u32, pkg: &str, sub: &str) -> String {
        format!("{}/{}", self.sdk_sandbox_package_path(uuid, ce, user, pkg), sub)
    }

    // -- rollback (app data snapshots)

    pub fn ce_rollback_base_path(&self, uuid: Option<&str>, user: u32) -> String {
        format!("{}/misc_ce/{}/rollback", self.data_path(uuid), user)
    }
    pub fn de_rollback_base_path(&self, uuid: Option<&str>, user: u32) -> String {
        format!("{}/misc_de/{}/rollback", self.data_path(uuid), user)
    }
    pub fn ce_rollback_path(&self, uuid: Option<&str>, user: u32, snapshot: i32) -> String {
        format!("{}/{}", self.ce_rollback_base_path(uuid, user), snapshot)
    }
    pub fn de_rollback_path(&self, uuid: Option<&str>, user: u32, snapshot: i32) -> String {
        format!("{}/{}", self.de_rollback_base_path(uuid, user), snapshot)
    }
    pub fn ce_rollback_package_path(&self, uuid: Option<&str>, user: u32, snapshot: i32, pkg: &str) -> String {
        format!("{}/{}", self.ce_rollback_path(uuid, user, snapshot), pkg)
    }
    pub fn de_rollback_package_path(&self, uuid: Option<&str>, user: u32, snapshot: i32, pkg: &str) -> String {
        format!("{}/{}", self.de_rollback_path(uuid, user, snapshot), pkg)
    }

    // -- media / misc

    /// `create_data_media_path`: `/data/media/<user>`.
    pub fn media_path(&self, uuid: Option<&str>, user: u32) -> String {
        format!("{}/media/{}", self.data_path(uuid), user)
    }
    /// `create_data_media_package_path`: `/data/media/<user>/Android/<data_type>/<pkg>`.
    pub fn media_package_path(&self, uuid: Option<&str>, user: u32, data_type: &str, pkg: &str) -> String {
        format!("{}/Android/{}/{}", self.media_path(uuid, user), data_type, pkg)
    }
    /// `create_data_misc_legacy_path`: `/data/misc/user/<user>`.
    pub fn misc_legacy_path(&self, user: u32) -> String {
        format!("{}/misc/user/{}", self.data_path(None), user)
    }
    /// `create_system_user_ce_path`.
    pub fn system_user_ce_path(&self, user: u32) -> String {
        format!("{}/system_ce/{}", self.data_path(None), user)
    }

    /// `/data/data_mirror`-style mirror dirs of `tryMountDataMirror`:
    /// `kind` is one of `data_ce`, `data_de`, `misc_ce`, `misc_de`.
    pub fn mirror_path(&self, kind: &str, uuid: &str) -> String {
        format!("{}/{}/{}", self.mirror.trim_end_matches('/'), kind, uuid)
    }

    // -- profiles

    pub fn primary_cur_profile_dir(&self, user: u32) -> String {
        format!("{}/cur/{}", self.android_profiles_dir(), user)
    }
    pub fn primary_current_profile_package_dir(&self, user: u32, pkg: &str) -> String {
        format!("{}/{}", self.primary_cur_profile_dir(user), pkg)
    }
    pub fn primary_ref_profile_dir(&self) -> String {
        format!("{}/ref", self.android_profiles_dir())
    }
    pub fn primary_reference_profile_package_dir(&self, pkg: &str) -> String {
        format!("{}/ref/{}", self.android_profiles_dir(), pkg)
    }

    /// `create_current_profile_path`. For a secondary dex the profile sits next to the dex under
    /// `oat/`: `<dir>/oat/<name>.cur.prof`.
    pub fn current_profile_path(&self, user: u32, pkg: &str, location: &str, secondary: bool) -> Option<String> {
        if secondary {
            let (dir, name) = secondary_dex_location(location)?;
            Some(format!("{dir}/oat/{name}{CURRENT_PROFILE_EXT}{PROFILE_EXT}"))
        } else {
            Some(format!("{}/{}", self.primary_current_profile_package_dir(user, pkg), location))
        }
    }

    /// `create_reference_profile_path`: `/data/misc/profiles/ref/<pkg>/<name>` or, for a secondary
    /// dex, `<dir>/oat/<name>.prof`.
    pub fn reference_profile_path(&self, pkg: &str, location: &str, secondary: bool) -> Option<String> {
        if secondary {
            let (dir, name) = secondary_dex_location(location)?;
            Some(format!("{dir}/oat/{name}{PROFILE_EXT}"))
        } else {
            Some(format!("{}/{}", self.primary_reference_profile_package_dir(pkg), location))
        }
    }

    /// `create_snapshot_profile_path`: the reference profile + `.snapshot`.
    pub fn snapshot_profile_path(&self, pkg: &str, profile_name: &str) -> String {
        format!("{}{SNAPSHOT_PROFILE_EXT}", self.reference_profile_path(pkg, profile_name, false).unwrap())
    }

    // -- dex output

    /// `<data>/dalvik-cache` (the C++ hard-codes `/data/dalvik-cache` in one place and uses
    /// `android_data_dir` in the other; both are the same on a device).
    pub fn dalvik_cache(&self) -> String {
        format!("{}/dalvik-cache", self.data)
    }

    /// `calculate_oat_file_path_default`: `<oat_dir>/<isa>/<apk base name>.odex`.
    pub fn calculate_oat_file_path(&self, oat_dir: &str, apk_path: &str, isa: &str) -> Option<String> {
        if !is_absolute_path(oat_dir) || !is_absolute_path(apk_path) || !is_valid_instruction_set(isa) {
            return None;
        }
        let end = apk_path.rfind('.')?;
        let start = apk_path[..=end].rfind('/')?;
        let res = format!("{}/{}/{}.odex", oat_dir, isa, &apk_path[start + 1..end]);
        (res.len() < PKG_PATH_MAX).then_some(res)
    }

    /// `calculate_odex_file_path_default`: the oat file next to the apk (`<apk dir>/oat/<isa>/...`).
    pub fn calculate_odex_file_path(&self, apk_path: &str, isa: &str) -> Option<String> {
        if !is_absolute_path(apk_path) || !is_valid_instruction_set(isa) {
            return None;
        }
        let end = apk_path.rfind('.')?;
        let start = apk_path[..=end].rfind('/')?;
        let oat_dir = format!("{}oat", &apk_path[..start + 1]);
        self.calculate_oat_file_path(&oat_dir, apk_path, isa)
    }

    /// `create_cache_path_default`: `<data>/dalvik-cache/<isa>/<path with / -> @>@classes.dex`.
    pub fn create_cache_path(&self, src: &str, isa: &str) -> Option<String> {
        if !is_absolute_path(src) || !is_valid_instruction_set(isa) {
            return None;
        }
        let mut s = String::with_capacity(src.len());
        for (i, c) in src.chars().enumerate() {
            s.push(if i > 0 && c == '/' { '@' } else { c });
        }
        let res = format!("{}/dalvik-cache/{}{}{}", self.data, isa, s, DALVIK_CACHE_POSTFIX);
        (res.len() < PKG_PATH_MAX).then_some(res)
    }

    /// `create_oat_out_path` of dexopt.cpp: where dex2oat writes the odex for `apk_path`.
    /// `oat_dir` of `None` (or starting with `!`: the old null marker) means the dalvik cache.
    pub fn oat_out_path(&self, apk_path: &str, isa: &str, oat_dir: Option<&str>, secondary: bool) -> Option<String> {
        if apk_path.len() >= PKG_PATH_MAX - 8 {
            return None;
        }
        match oat_dir {
            Some(d) if !d.starts_with('!') => {
                if !secondary && !self.validate_apk_path(d) {
                    return None;
                }
                self.calculate_oat_file_path(d, apk_path, isa)
            }
            _ => self.create_cache_path(apk_path, isa),
        }
    }

    /// `create_secondary_dex_oat_layout`: (oat dir, oat/isa dir, odex path) of a secondary dex.
    pub fn secondary_dex_oat_layout(&self, dex_path: &str, isa: &str) -> Option<(String, String, String)> {
        let idx = dex_path.rfind('/')?;
        let oat_dir = format!("{}/oat", &dex_path[..idx]);
        let oat_isa_dir = format!("{oat_dir}/{isa}");
        let oat_path = self.oat_out_path(dex_path, isa, Some(&oat_dir), true)?;
        Some((oat_dir, oat_isa_dir, oat_path))
    }

    // -- validation of caller supplied paths (utils.cpp)

    /// `validate_apk_path_internal`: is `path` an apk path under one of the allowed roots, at
    /// most `max_subdirs` directories deep?
    fn validate_apk_path_internal(&self, path: &str, max_subdirs: usize) -> bool {
        let candidates = [
            self.android_app_dir(),
            self.android_staging_dir(),
            self.android_app_private_dir(),
            self.android_app_ephemeral_dir(),
            self.asec_dir(),
        ];
        for dir in candidates.iter().filter(|d| !d.is_empty()) {
            if validate_path(dir, path, max_subdirs) {
                return true;
            }
        }
        let expand = self.mnt_expand_dir();
        if path.starts_with(&expand) {
            // Rewrite the path as if it were on internal storage, and test that.
            if let Some(rel) = path.get(expand.len() + 1..).and_then(|r| r.find('/')) {
                let end = expand.len() + 1 + rel;
                let modified = format!("{}{}", self.android_data_dir(), &path[end + 1..]);
                return self.validate_apk_path_internal(&modified, max_subdirs);
            }
        }
        false
    }

    /// `validate_apk_path`: 2 levels of subdirectories at most.
    pub fn validate_apk_path(&self, path: &str) -> bool {
        self.validate_apk_path_internal(path, 2)
    }

    /// `validate_apk_path_subdirs`: 4 levels.
    pub fn validate_apk_path_subdirs(&self, path: &str) -> bool {
        self.validate_apk_path_internal(path, 4)
    }

    /// `validate_system_app_path`.
    pub fn validate_system_app_path(&self, path: &str) -> bool {
        self.android_system_dirs().iter().any(|d| validate_path(d, path, 1))
    }

    /// `validate_secondary_dex_path`: `dex_path` must lie inside the app's own data dir
    /// of the given storage (`ce`) of the user of `uid`.
    pub fn validate_secondary_dex_path(
        &self,
        pkg: &str,
        dex_path: &str,
        uuid: Option<&str>,
        uid: u32,
        ce: bool,
        legacy: bool,
    ) -> bool {
        if dex_path.is_empty()
            || !dex_path.starts_with('/')
            || dex_path.ends_with('/')
            || dex_path.contains("/.")
            || dex_path.len() > PKG_PATH_MAX
        {
            return false;
        }
        let user = multiuser_get_user_id(uid);
        let app_private = if ce {
            self.user_ce_package_path(uuid, user, pkg, legacy)
        } else {
            self.user_de_package_path(uuid, user, pkg)
        };
        if dex_path.starts_with(&app_private) {
            return true;
        }
        // The check above might fail if the dex file is accessed via the /data/user/0 symlink.
        dex_path.starts_with(&self.user_ce_package_path_as_user_link(uuid, user, pkg))
    }
}

/// What `createAppDataLocked` computes for an app: owner, gids and modes of its data dirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppDirSpec {
    pub uid: u32,
    /// Group of the app dir itself: the uid.
    pub gid: u32,
    /// Group of `cache` and `code_cache`: `uid + 10000` (the uid itself for non-app ids).
    pub cache_gid: u32,
    /// `0700` for `targetSdkVersion >= 24` (N), else `0751`.
    pub target_mode: u32,
}

/// `MIN_RESTRICTED_HOME_SDK_VERSION`.
pub const MIN_RESTRICTED_HOME_SDK_VERSION: i32 = 24;

pub fn app_dir_spec(user: u32, app_id: u32, target_sdk_version: i32) -> AppDirSpec {
    let uid = multiuser_get_uid(user, app_id);
    AppDirSpec {
        uid,
        gid: uid,
        cache_gid: multiuser_get_cache_gid(user, app_id).unwrap_or(uid),
        target_mode: if target_sdk_version >= MIN_RESTRICTED_HOME_SDK_VERSION { 0o700 } else { 0o751 },
    }
}

/// `get_secondary_dex_location`: (parent dir, file name) of a secondary dex path.
pub fn secondary_dex_location(dex_path: &str) -> Option<(&str, &str)> {
    let i = dex_path.rfind('/')?;
    if i == dex_path.len() - 1 {
        return None;
    }
    Some((&dex_path[..i], &dex_path[i + 1..]))
}

/// `is_absolute_path` of dexopt.cpp (no `..` anywhere).
pub fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains("..")
}

/// `is_valid_instruction_set`.
pub fn is_valid_instruction_set(isa: &str) -> bool {
    !isa.contains('/')
}

/// `validate_path` of utils.cpp: `path` starts with `dir` (which ends in `/`, no `..`), has no
/// `..` component and at most `max_subdirs` directory components below `dir`. Like the C++ (`if
/// (pos > last + 1) count++`) only components longer than one character are counted.
pub fn validate_path(dir: &str, path: &str, max_subdirs: usize) -> bool {
    if !dir.starts_with('/') || !dir.ends_with('/') || dir.contains("..") {
        return false;
    }
    if !path.starts_with(dir) {
        return false;
    }
    let mut last = dir.len();
    let mut count = 0usize;
    while let Some(rel) = path[last..].find('/') {
        let pos = last + rel;
        if pos > last + 1 {
            count += 1;
        }
        if &path[last..pos] == ".." {
            return false;
        }
        last = pos + 1;
    }
    if &path[last..] == ".." {
        return false;
    }
    count <= max_subdirs
}

fn replace_ext(oat_path: &str, new_ext: &str) -> Option<String> {
    // A standard dalvik-cache entry: replace ".dex".
    if let Some(stem) = oat_path.strip_suffix(".dex") {
        return Some(format!("{stem}{new_ext}"));
    }
    // An odex entry (the extension may not be last in the OTA case).
    if let Some(pos) = oat_path.rfind(".odex") {
        let mut s = oat_path.to_string();
        s.replace_range(pos..pos + ".odex".len(), new_ext);
        return Some(s);
    }
    None
}

/// `create_image_filename`: the app image (`.art`) next to an oat file.
pub fn image_path_for_oat(oat_path: &str) -> Option<String> {
    replace_ext(oat_path, ".art")
}

/// `create_vdex_filename`: the `.vdex` next to an oat file.
pub fn vdex_path_for_oat(oat_path: &str) -> Option<String> {
    replace_ext(oat_path, ".vdex")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l() -> Layout {
        Layout::new("/data")
    }

    #[test]
    fn data_paths_per_volume() {
        let l = l();
        assert_eq!(l.data_path(None), "/data");
        assert_eq!(l.data_path(Some("TEST")), "/data/local/tmp");
        assert_eq!(l.data_path(Some("6ab2-1234")), "/mnt/expand/6ab2-1234");
        assert_eq!(l.data_path(Some("../x")), "/mnt/expand/.invalid-uuid");
        let mut l2 = Layout::new("/data/");
        l2.allow_test_uuid = false;
        assert_eq!(l2.data, "/data");
        assert_eq!(l2.data_path(Some("TEST")), "/mnt/expand/TEST");
    }

    #[test]
    fn user_package_paths() {
        let l = l();
        assert_eq!(l.user_ce_package_path(None, 0, "com.a.b", false), "/data/user/0/com.a.b");
        assert_eq!(l.user_ce_package_path(None, 0, "com.a.b", true), "/data/data/com.a.b");
        // the legacy dir only applies to user 0 of the internal volume
        assert_eq!(l.user_ce_package_path(None, 10, "com.a.b", true), "/data/user/10/com.a.b");
        assert_eq!(l.user_ce_package_path(Some("U"), 0, "com.a.b", true), "/mnt/expand/U/user/0/com.a.b");
        assert_eq!(l.user_ce_package_path_as_user_link(None, 0, "com.a.b"), "/data/user/0/com.a.b");
        assert_eq!(l.user_de_package_path(None, 0, "com.a.b"), "/data/user_de/0/com.a.b");
        assert_eq!(l.user_de_package_path(Some("U"), 11, "p.q"), "/mnt/expand/U/user_de/11/p.q");
        assert_eq!(l.data_app_path(None), "/data/app");
        assert_eq!(l.data_app_path(Some("U")), "/mnt/expand/U/app");
    }

    #[test]
    fn sdk_sandbox_and_rollback_paths() {
        let l = l();
        assert_eq!(l.sdk_sandbox_path(None, true, 0), "/data/misc_ce/0/sdksandbox");
        assert_eq!(l.sdk_sandbox_path(None, false, 10), "/data/misc_de/10/sdksandbox");
        assert_eq!(l.sdk_sandbox_package_path(None, true, 0, "a.b"), "/data/misc_ce/0/sdksandbox/a.b");
        assert_eq!(
            l.sdk_sandbox_sdk_path(None, false, 0, "a.b", "com.sdk@x1"),
            "/data/misc_de/0/sdksandbox/a.b/com.sdk@x1"
        );
        assert_eq!(l.ce_rollback_base_path(None, 0), "/data/misc_ce/0/rollback");
        assert_eq!(l.ce_rollback_package_path(None, 0, 7, "a.b"), "/data/misc_ce/0/rollback/7/a.b");
        assert_eq!(l.de_rollback_package_path(None, 3, 7, "a.b"), "/data/misc_de/3/rollback/7/a.b");
    }

    #[test]
    fn media_and_misc_paths() {
        let l = l();
        assert_eq!(l.media_path(None, 0), "/data/media/0");
        assert_eq!(l.media_package_path(None, 0, "obb", "a.b"), "/data/media/0/Android/obb/a.b");
        assert_eq!(l.misc_legacy_path(10), "/data/misc/user/10");
        assert_eq!(l.system_user_ce_path(0), "/data/system_ce/0");
        assert_eq!(l.mirror_path("data_ce", "U"), "/data_mirror/data_ce/U");
    }

    #[test]
    fn profile_paths() {
        let l = l();
        assert_eq!(l.primary_cur_profile_dir(0), "/data/misc/profiles/cur/0");
        assert_eq!(l.primary_current_profile_package_dir(10, "a.b"), "/data/misc/profiles/cur/10/a.b");
        assert_eq!(l.primary_ref_profile_dir(), "/data/misc/profiles/ref");
        assert_eq!(l.primary_reference_profile_package_dir("a.b"), "/data/misc/profiles/ref/a.b");
        assert_eq!(
            l.current_profile_path(0, "a.b", "primary.prof", false).unwrap(),
            "/data/misc/profiles/cur/0/a.b/primary.prof"
        );
        assert_eq!(
            l.reference_profile_path("a.b", "primary.prof", false).unwrap(),
            "/data/misc/profiles/ref/a.b/primary.prof"
        );
        assert_eq!(
            l.snapshot_profile_path("a.b", "primary.prof"),
            "/data/misc/profiles/ref/a.b/primary.prof.snapshot"
        );
        // secondary dex: profiles sit next to the dex in oat/
        let dex = "/data/user/0/a.b/files/x.jar";
        assert_eq!(
            l.current_profile_path(0, "a.b", dex, true).unwrap(),
            "/data/user/0/a.b/files/oat/x.jar.cur.prof"
        );
        assert_eq!(l.reference_profile_path("a.b", dex, true).unwrap(), "/data/user/0/a.b/files/oat/x.jar.prof");
        assert_eq!(l.reference_profile_path("a.b", "/x/", true), None);
    }

    #[test]
    fn oat_paths() {
        let l = l();
        assert_eq!(
            l.calculate_oat_file_path("/data/app/~~x/a.b-y/oat", "/data/app/~~x/a.b-y/base.apk", "arm64").unwrap(),
            "/data/app/~~x/a.b-y/oat/arm64/base.odex"
        );
        assert_eq!(
            l.calculate_odex_file_path("/data/app/~~x/a.b-y/base.apk", "x86_64").unwrap(),
            "/data/app/~~x/a.b-y/oat/x86_64/base.odex"
        );
        assert_eq!(
            l.create_cache_path("/system/framework/x.jar", "arm64").unwrap(),
            "/data/dalvik-cache/arm64/system@framework@x.jar@classes.dex"
        );
        assert_eq!(l.dalvik_cache(), "/data/dalvik-cache");
        // rejects relative, `..`, and an isa with a slash
        assert_eq!(l.calculate_oat_file_path("oat", "/a/b.apk", "arm"), None);
        assert_eq!(l.calculate_oat_file_path("/o/../x", "/a/b.apk", "arm"), None);
        assert_eq!(l.calculate_oat_file_path("/o", "/a/b.apk", "a/b"), None);
        assert_eq!(l.calculate_oat_file_path("/o", "/a/b", "arm"), None); // no extension
    }

    #[test]
    fn oat_out_path_dalvik_cache_vs_oat_dir() {
        let l = l();
        let apk = "/data/app/~~x/a.b-y/base.apk";
        assert_eq!(
            l.oat_out_path(apk, "arm64", None, false).unwrap(),
            "/data/dalvik-cache/arm64/data@app@~~x@a.b-y@base.apk@classes.dex"
        );
        assert_eq!(
            l.oat_out_path(apk, "arm64", Some("!"), false).unwrap(),
            "/data/dalvik-cache/arm64/data@app@~~x@a.b-y@base.apk@classes.dex"
        );
        assert_eq!(
            l.oat_out_path(apk, "arm64", Some("/data/app/~~x/a.b-y/oat"), false).unwrap(),
            "/data/app/~~x/a.b-y/oat/arm64/base.odex"
        );
        // an oat dir outside the app dirs is refused for primary apks...
        assert_eq!(l.oat_out_path(apk, "arm64", Some("/sdcard/oat"), false), None);
        // ...but not for secondary dex (validated elsewhere)
        assert_eq!(
            l.oat_out_path("/data/user/0/a.b/x.jar", "arm64", Some("/data/user/0/a.b/oat"), true).unwrap(),
            "/data/user/0/a.b/oat/arm64/x.odex"
        );
    }

    #[test]
    fn extension_replacement() {
        assert_eq!(vdex_path_for_oat("/o/arm64/base.odex").unwrap(), "/o/arm64/base.vdex");
        assert_eq!(image_path_for_oat("/o/arm64/base.odex").unwrap(), "/o/arm64/base.art");
        assert_eq!(
            vdex_path_for_oat("/data/dalvik-cache/arm64/a@b@classes.dex").unwrap(),
            "/data/dalvik-cache/arm64/a@b@classes.vdex"
        );
        // OTA: the odex is not the last extension
        assert_eq!(vdex_path_for_oat("/o/arm64/base.odex.b").unwrap(), "/o/arm64/base.vdex.b");
        assert_eq!(vdex_path_for_oat("/o/arm64/base.bin"), None);
    }

    #[test]
    fn secondary_dex_layout() {
        let l = l();
        let (oat_dir, isa_dir, oat) = l.secondary_dex_oat_layout("/data/user/0/a.b/files/x.jar", "arm64").unwrap();
        assert_eq!(oat_dir, "/data/user/0/a.b/files/oat");
        assert_eq!(isa_dir, "/data/user/0/a.b/files/oat/arm64");
        assert_eq!(oat, "/data/user/0/a.b/files/oat/arm64/x.odex");
        assert_eq!(l.secondary_dex_oat_layout("nope", "arm64"), None);
    }

    #[test]
    fn app_dir_specs() {
        let s = app_dir_spec(0, 10123, 34);
        assert_eq!(s, AppDirSpec { uid: 10123, gid: 10123, cache_gid: 20123, target_mode: 0o700 });
        let s = app_dir_spec(10, 10123, 23);
        assert_eq!(s, AppDirSpec { uid: 1_010_123, gid: 1_010_123, cache_gid: 1_020_123, target_mode: 0o751 });
        // an app id outside the app range has no cache gid: the uid is used
        let s = app_dir_spec(0, 1000, 24);
        assert_eq!((s.uid, s.cache_gid, s.target_mode), (1000, 1000, 0o700));
    }

    #[test]
    fn validate_path_rules() {
        // at most N subdirectories below the dir, no `..`
        assert!(validate_path("/data/app/", "/data/app/x.apk", 2));
        assert!(validate_path("/data/app/", "/data/app/aa/bb/x.apk", 2));
        assert!(!validate_path("/data/app/", "/data/app/aa/bb/cc/x.apk", 2));
        assert!(validate_path("/data/app/", "/data/app/aa/bb/cc/x.apk", 3));
        // bug-compatible: a one-character component is not counted (`pos > last + 1`)
        assert!(validate_path("/data/app/", "/data/app/a/b/c/d/x.apk", 0));
        assert!(!validate_path("/data/app/", "/data/app/../x.apk", 2));
        assert!(!validate_path("/data/app/", "/data/app/a/..", 2));
        assert!(!validate_path("/data/app/", "/other/x.apk", 2));
        assert!(!validate_path("/data/app", "/data/app/x.apk", 2)); // dir must end with /
        assert!(!validate_path("data/app/", "data/app/x.apk", 2));
        assert!(!validate_path("/data/../app/", "/data/../app/x", 2));
        // doubled slash: the empty component is not counted
        assert!(validate_path("/data/app/", "/data/app//aa/bb//x.apk", 2));
    }

    #[test]
    fn apk_path_validation() {
        let mut l = l();
        l.asec = "/mnt/asec".into();
        assert!(l.validate_apk_path("/data/app/~~r/a.b-1/base.apk"));
        assert!(!l.validate_apk_path("/data/app/~~r/a.b-1/lib/arm64/x.so")); // 3 deep
        assert!(l.validate_apk_path_subdirs("/data/app/~~r/a.b-1/lib/arm64/x.so"));
        assert!(l.validate_apk_path("/data/app-staging/session_1/base.apk"));
        assert!(l.validate_apk_path("/data/app-private/a.b/base.apk"));
        assert!(l.validate_apk_path("/data/app-ephemeral/a.b/base.apk"));
        assert!(l.validate_apk_path("/mnt/asec/a.b-1/base.apk"));
        assert!(!l.validate_apk_path("/data/user/0/a.b/x.apk"));
        assert!(!l.validate_apk_path("/data/app/../../etc/passwd"));
        // adopted volume: validated as if on internal storage
        assert!(l.validate_apk_path("/mnt/expand/6ab2-1234/app/~~r/a.b-1/base.apk"));
        assert!(!l.validate_apk_path("/mnt/expand/6ab2-1234/user/0/a.b/x.apk"));
        assert!(!l.validate_apk_path("/mnt/expand/6ab2-1234"));
    }

    #[test]
    fn system_app_paths() {
        let l = l();
        assert!(l.validate_system_app_path("/system/app/Foo/Foo.apk"));
        assert!(l.validate_system_app_path("/system/priv-app/Foo/Foo.apk"));
        assert!(l.validate_system_app_path("/vendor/app/Foo.apk"));
        assert!(!l.validate_system_app_path("/system/app/aa/bb/Foo.apk"));
        assert!(!l.validate_system_app_path("/data/app/Foo.apk"));
    }

    #[test]
    fn secondary_dex_path_validation() {
        let l = l();
        let ok = |p: &str, ce: bool| l.validate_secondary_dex_path("a.b", p, None, 10123, ce, false);
        assert!(ok("/data/user/0/a.b/files/x.jar", true));
        assert!(ok("/data/user_de/0/a.b/x.jar", false));
        assert!(!ok("/data/user_de/0/a.b/x.jar", true));
        assert!(!ok("/data/user/0/other/x.jar", true));
        assert!(!ok("/data/user/0/a.b/.hidden/x.jar", true)); // "/." anywhere
        assert!(!ok("/data/user/0/a.b/dir/", true));
        assert!(!ok("relative/x.jar", true));
        assert!(!ok("", true));
        // via the legacy /data/data dir
        assert!(l.validate_secondary_dex_path("a.b", "/data/data/a.b/x.jar", None, 10123, true, true));
        // and the /data/user/0 symlink spelling still validates when the real dir is /data/data
        assert!(l.validate_secondary_dex_path("a.b", "/data/user/0/a.b/x.jar", None, 10123, true, true));
        // another user
        assert!(l.validate_secondary_dex_path("a.b", "/data/user/10/a.b/x.jar", None, 1_010_123, true, false));
        assert!(!l.validate_secondary_dex_path("a.b", "/data/user/0/a.b/x.jar", None, 1_010_123, true, false));
    }
}
