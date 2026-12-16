//! The operations of `InstalldNativeService` that deal with app data: users, app data dirs,
//! clearing / destroying / fixing them, moving an app between volumes, SDK sandbox dirs,
//! snapshots, volume mirrors.
//!
//! Every method corresponds to the `IInstalld` method of the same (snake case) name and returns
//! `Result<_, rbbinder::Status>` with the exception/errno `InstalldNativeService.cpp` reports.
//! Caller checks (`ENFORCE_UID`) are done by the binder layer ([`crate::service`]); argument
//! checks (`CHECK_ARGUMENT_*`, `ENFORCE_VALID_USER`) are done here, so the core can be driven
//! directly in tests. Locking mirrors `GRANULAR_LOCKS`: a per-user `RwLock` then a per-package
//! `Mutex`; this implementation takes them in that fixed order everywhere (no inversions).
//!
//! SELinux relabelling (`restorecon`) is a no-op: the `seInfo` arguments are accepted and ignored,
//! as is the project-quota machinery (quota is unsupported: see [`Installd::is_quota_supported`]).

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::{Arc, Mutex, RwLock};

use crate::dexopt::DexOptStatus;
use crate::exec::{DexoptRunner, ProfmanRunner};
use crate::fs::{FileType, Fs};
use crate::fsutil::*;
use crate::ids::*;
use crate::layout::*;
use crate::props::Properties;
use crate::types::*;
use crate::validate::*;

// ---------------------------------------------------------------------------------------------
// Mounts seam
// ---------------------------------------------------------------------------------------------

/// What installd asks of the kernel's mount table: `tryMountDataMirror` bind-mounts, and
/// `invalidateMounts` reads `/proc/mounts`.
pub trait Mounter: Send + Sync {
    /// `mount(src, dst, NULL, MS_NOSUID|MS_NODEV|MS_NOATIME|MS_BIND|MS_NOEXEC)`.
    fn bind_mount(&self, src: &str, dst: &str) -> io::Result<()>;
    fn umount(&self, path: &str) -> io::Result<()>;
    fn proc_mounts(&self) -> io::Result<String>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RealMounter;

impl Mounter for RealMounter {
    fn bind_mount(&self, src: &str, dst: &str) -> io::Result<()> {
        let (s, d) = (std::ffi::CString::new(src)?, std::ffi::CString::new(dst)?);
        let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOATIME | libc::MS_BIND | libc::MS_NOEXEC;
        // SAFETY: valid C strings, null fstype/data.
        let r = unsafe { libc::mount(s.as_ptr(), d.as_ptr(), std::ptr::null(), flags, std::ptr::null()) };
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
    fn umount(&self, path: &str) -> io::Result<()> {
        let p = std::ffi::CString::new(path)?;
        // SAFETY: valid C string.
        let r = unsafe { libc::umount(p.as_ptr()) };
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
    fn proc_mounts(&self) -> io::Result<String> {
        std::fs::read_to_string("/proc/mounts")
    }
}

/// Records mounts instead of doing them (tests).
#[derive(Default)]
pub struct FakeMounter {
    pub mounts: Mutex<Vec<(String, String)>>,
    pub umounted: Mutex<Vec<String>>,
    pub proc_mounts: Mutex<String>,
}

impl Mounter for FakeMounter {
    fn bind_mount(&self, src: &str, dst: &str) -> io::Result<()> {
        self.mounts.lock().unwrap().push((src.into(), dst.into()));
        Ok(())
    }
    fn umount(&self, path: &str) -> io::Result<()> {
        let mut m = self.mounts.lock().unwrap();
        if let Some(i) = m.iter().position(|(_, d)| d == path) {
            m.remove(i);
            self.umounted.lock().unwrap().push(path.to_string());
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        }
    }
    fn proc_mounts(&self) -> io::Result<String> {
        Ok(self.proc_mounts.lock().unwrap().clone())
    }
}

/// The part of `invalidateMounts` that reads `/proc/mounts`: the external storage mounts as
/// `source -> mount point`. With FUSE (`persist.sys.fuse`) these are
/// `/mnt/pass_through/(0|N/XXXX-XXXX)...`, otherwise the sdcardfs ones under `/mnt/runtime/default/`.
pub fn parse_storage_mounts(proc_mounts: &str, fuse: bool) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in proc_mounts.lines() {
        let mut it = line.split(' ');
        let (Some(source), Some(target)) = (it.next(), it.next()) else { continue };
        let hit = if fuse { is_pass_through_mount(target) } else { target.starts_with("/mnt/runtime/default/") };
        if hit {
            out.insert(source.to_string(), target.to_string());
        }
    }
    out
}

/// `^/mnt/pass_through/(0|[0-9]+/[A-Z0-9]{4}-[A-Z0-9]{4}).*`
fn is_pass_through_mount(target: &str) -> bool {
    let Some(rest) = target.strip_prefix("/mnt/pass_through/") else { return false };
    if rest.starts_with('0') {
        return true; // "0" then anything
    }
    let Some((user, vol)) = rest.split_once('/') else { return false };
    if user.is_empty() || !user.bytes().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let vol = vol.as_bytes();
    vol.len() >= 9
        && vol[..9]
            .iter()
            .enumerate()
            .all(|(i, c)| if i == 4 { *c == b'-' } else { c.is_ascii_uppercase() || c.is_ascii_digit() })
}

/// `^/mnt/pass_through/[0-9]+/emulated` (a prefix match: `regex_match` of the C++ is anchored at
/// both ends but the pattern has no `$`, and `std::regex_match` requires a full match, so it only
/// matches the exact `.../emulated` string).
fn is_pass_through_emulated(p: &str) -> bool {
    let Some(rest) = p.strip_prefix("/mnt/pass_through/") else { return false };
    let Some((digits, tail)) = rest.split_once('/') else { return false };
    !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) && tail == "emulated"
}

// ---------------------------------------------------------------------------------------------
// Locks
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Locks {
    users: Mutex<HashMap<u32, Arc<RwLock<()>>>>,
    pkgs: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

// ---------------------------------------------------------------------------------------------
// The service core
// ---------------------------------------------------------------------------------------------

/// The result of creating one app's data: both inodes (-1 when not created) and the status.
pub struct AppDataOutcome {
    pub status: Res<()>,
    pub ce_data_inode: i64,
    pub de_data_inode: i64,
}

/// installd, minus the binder.
pub struct Installd {
    pub(crate) layout: Layout,
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) props: Arc<dyn Properties>,
    pub(crate) dex_runner: Arc<DexoptRunner>,
    pub(crate) profman_runner: Arc<ProfmanRunner>,
    pub(crate) mounter: Arc<dyn Mounter>,
    locks: Locks,
    pub(crate) cache_quotas: Mutex<HashMap<u32, i64>>,
    pub(crate) storage_mounts: Mutex<BTreeMap<String, String>>,
    pub(crate) dexopt_status: DexOptStatus,
}

impl Installd {
    pub fn new(
        layout: Layout,
        fs: Arc<dyn Fs>,
        props: Arc<dyn Properties>,
        dex_runner: Arc<DexoptRunner>,
        profman_runner: Arc<ProfmanRunner>,
    ) -> Installd {
        Installd {
            layout,
            fs,
            props,
            dex_runner,
            profman_runner,
            mounter: Arc::new(RealMounter),
            locks: Locks::default(),
            cache_quotas: Mutex::new(HashMap::new()),
            storage_mounts: Mutex::new(BTreeMap::new()),
            dexopt_status: DexOptStatus::default(),
        }
    }

    /// Replaces the mount seam (tests).
    pub fn with_mounter(mut self, m: Arc<dyn Mounter>) -> Installd {
        self.mounter = m;
        self
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Sets a system property in the property source (when it is writable).
    pub fn set_property(&self, key: &str, value: &str) {
        self.props.set(key, value);
    }

    // -- locking ----------------------------------------------------------------------------

    fn user_lock(&self, u: u32) -> Arc<RwLock<()>> {
        self.locks.users.lock().unwrap().entry(u).or_default().clone()
    }
    fn pkg_lock(&self, p: &str) -> Arc<Mutex<()>> {
        self.locks.pkgs.lock().unwrap().entry(p.to_string()).or_default().clone()
    }
    /// `LOCK_USER()`: exclusive access to a user's storage.
    pub(crate) fn with_user_write<R>(&self, user: u32, f: impl FnOnce() -> R) -> R {
        let l = self.user_lock(user);
        let _g = l.write().unwrap_or_else(|e| e.into_inner());
        f()
    }
    /// Exclusive access to several users' storage (ascending order, so no two callers can invert).
    pub(crate) fn with_users_write<R>(&self, users: &[u32], f: impl FnOnce() -> R) -> R {
        let mut sorted = users.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let locks: Vec<Arc<RwLock<()>>> = sorted.iter().map(|u| self.user_lock(*u)).collect();
        let _guards: Vec<_> = locks.iter().map(|l| l.write().unwrap_or_else(|e| e.into_inner())).collect();
        f()
    }
    /// `LOCK_USER_READ()`.
    pub(crate) fn with_user_read<R>(&self, user: u32, f: impl FnOnce() -> R) -> R {
        let l = self.user_lock(user);
        let _g = l.read().unwrap_or_else(|e| e.into_inner());
        f()
    }
    /// `LOCK_PACKAGE()`.
    pub(crate) fn with_pkg<R>(&self, pkg: &str, f: impl FnOnce() -> R) -> R {
        let l = self.pkg_lock(pkg);
        let _g = l.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }
    /// `LOCK_PACKAGE_USER()`.
    pub(crate) fn with_pkg_user<R>(&self, pkg: &str, user: u32, f: impl FnOnce() -> R) -> R {
        self.with_user_read(user, || self.with_pkg(pkg, f))
    }

    // -- path helpers -----------------------------------------------------------------------

    /// `lstat(<data>/data)` is a real directory: the legacy layout where user 0 lives in `/data/data`.
    pub(crate) fn legacy_data_data(&self) -> bool {
        self.fs.lstat(&format!("{}/data", self.layout.data)).is_ok_and(|s| s.is_dir())
    }
    pub(crate) fn user_ce_path(&self, uuid: Option<&str>, user: u32) -> String {
        let legacy = uuid.is_none() && user == 0 && self.legacy_data_data();
        self.layout.user_ce_path(uuid, user, legacy)
    }
    pub(crate) fn ce_pkg_path(&self, uuid: Option<&str>, user: u32, pkg: &str) -> String {
        format!("{}/{}", self.user_ce_path(uuid, user), pkg)
    }
    /// `create_data_user_ce_package_path(..., ce_data_inode)`: the entry of the user dir with that
    /// inode if there is one (the name of a CE dir is not readable while its storage is locked).
    pub(crate) fn ce_pkg_path_inode(&self, uuid: Option<&str>, user: u32, pkg: &str, inode: i64) -> String {
        let fallback = self.ce_pkg_path(uuid, user, pkg);
        self.resolve_by_inode(&self.user_ce_path(uuid, user), inode, fallback)
    }
    pub(crate) fn de_pkg_path(&self, uuid: Option<&str>, user: u32, pkg: &str) -> String {
        self.layout.user_de_package_path(uuid, user, pkg)
    }

    /// `resolve_ce_path_by_inode_or_fallback`.
    pub(crate) fn resolve_by_inode(&self, root: &str, inode: i64, fallback: String) -> String {
        if inode == 0 {
            return fallback;
        }
        match self.fs.read_dir(root) {
            Err(_) => fallback,
            Ok(entries) => entries
                .into_iter()
                .find(|e| e.ino == inode as u64)
                .map_or(fallback, |e| format!("{root}/{}", e.name)),
        }
    }

    /// `write_path_inode`: remember the inode of child `name` in an xattr of `parent`.
    pub(crate) fn write_path_inode(&self, parent: &str, name: &str, xattr: &str) -> Res<()> {
        let Ok(st) = self.fs.stat(&format!("{parent}/{name}")) else { return Ok(()) };
        let want = st.ino.to_ne_bytes();
        if let Ok(Some(v)) = self.fs.getxattr(parent, xattr)
            && v == want
        {
            return Ok(());
        }
        match self.fs.setxattr(parent, xattr, &want) {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => Ok(()),
            Err(e) => Err(error_io(&e, format!("Failed to write xattr {xattr} at {parent}"))),
        }
    }

    /// `read_path_inode`: the current path of child `name` of `parent` (found by the inode kept in
    /// an xattr), or `parent/name`.
    pub(crate) fn read_path_inode(&self, parent: &str, name: &str, xattr: &str) -> String {
        let fallback = format!("{parent}/{name}");
        let Ok(Some(v)) = self.fs.getxattr(parent, xattr) else { return fallback };
        let Ok(raw) = <[u8; 8]>::try_from(v.as_slice()) else { return fallback };
        let inode = u64::from_ne_bytes(raw);
        if inode == 0 {
            return fallback;
        }
        self.resolve_by_inode(parent, inode as i64, fallback)
    }

    pub(crate) fn remove_path_xattr(&self, path: &str, xattr: &str) {
        let _ = self.fs.removexattr(path, xattr);
    }

    fn path_inode(&self, path: &str) -> Res<i64> {
        self.fs
            .stat(path)
            .map(|s| s.ino as i64)
            .map_err(|e| error_io(&e, format!("Failed to get_path_inode for {path}")))
    }

    // -- one-time setup ----------------------------------------------------------------------

    /// `ensure_config_user_dirs`: `/data/misc/user/<user>`, writable by system, readable by the
    /// user's apps (0750, `u<user>_system`:`u<user>_everybody`).
    fn ensure_config_user_dirs(&self, user: u32) -> bool {
        let uid = multiuser_get_uid(user, AID_SYSTEM);
        let gid = multiuser_get_uid(user, AID_EVERYBODY);
        fs_prepare_dir(&*self.fs, &self.layout.misc_legacy_path(user), 0o750, uid, gid) == 0
    }

    /// What `installd`'s `main` does before publishing (`initialize_directories`), minus the
    /// legacy upgrade paths: user 0's `/data/misc/user` dir and the layout version file.
    pub fn initialize_directories(&self) -> Res<()> {
        if !self.ensure_config_user_dirs(0) {
            return Err(error_code(libc::EIO, "Failed to setup misc for user 0"));
        }
        let dir = format!("{}/misc/installd", self.layout.data);
        let _ = fs_prepare_dir(&*self.fs, &dir, 0o700, 0, 0);
        let v = format!("{dir}/layout_version");
        if self.fs.read_file(&v).map(|d| d.starts_with(b"3")).unwrap_or(false) {
            return Ok(());
        }
        self.fs.write_file(&v, b"3", 0o600).map_err(|e| error_io(&e, format!("Failed to save version to {v}")))
    }

    /// What init.rc and vold create that installd relies on: `/data/{app,user,user_de,dalvik-cache,
    /// misc/profiles/{cur,ref}...}` with their modes, and the per-user storage of `user`.
    /// (Android leaves these to `init.rc` and `vold`; we have neither.) Idempotent.
    pub fn init_layout(&self, user: u32) -> Res<()> {
        let d = &self.layout.data;
        let sys = AID_SYSTEM;
        let dirs: Vec<(String, u32, u32, u32)> = vec![
            (d.clone(), 0o771, sys, sys),
            (format!("{d}/app"), 0o771, sys, sys),
            (format!("{d}/app-private"), 0o771, sys, sys),
            (format!("{d}/app-staging"), 0o751, sys, sys),
            (format!("{d}/app-lib"), 0o771, sys, sys),
            (format!("{d}/dalvik-cache"), 0o771, 0, 0),
            (format!("{d}/user"), 0o511, sys, sys),
            (format!("{d}/user_de"), 0o511, sys, sys),
            (format!("{d}/misc"), 0o771, 0, 0),
            (format!("{d}/misc/user"), 0o771, 0, 0),
            (format!("{d}/misc/profiles"), 0o771, sys, sys),
            (format!("{d}/misc/profiles/cur"), 0o771, sys, sys),
            (format!("{d}/misc/profiles/ref"), 0o771, sys, sys),
            (format!("{d}/misc/profman"), 0o770, sys, AID_SHELL),
            (format!("{d}/misc_ce"), 0o551, sys, AID_MISC),
            (format!("{d}/misc_de"), 0o551, sys, AID_MISC),
            (format!("{d}/media"), 0o550, AID_MEDIA_RW, AID_MEDIA_RW),
        ];
        // the app data isolation mirrors (init.rc: `mkdir /data_mirror/<kind> 0700 root root`)
        let mirror = self.layout.mirror.trim_end_matches('/').to_string();
        let mut dirs = dirs;
        dirs.push((mirror.clone(), 0o700, 0, 0));
        for kind in ["data_ce", "data_de", "misc_ce", "misc_de"] {
            dirs.push((format!("{mirror}/{kind}"), 0o700, 0, 0));
        }
        for (p, m, u, g) in dirs {
            if fs_prepare_dir(&*self.fs, &p, m, u, g) != 0 {
                return Err(error_code(libc::EIO, format!("Failed to prepare {p}")));
            }
        }
        let uid = multiuser_get_uid(user, AID_SYSTEM);
        let per_user = [
            (self.layout.user_ce_path(None, user, false), 0o771),
            (self.layout.user_de_path(None, user), 0o771),
            (self.layout.primary_cur_profile_dir(user), 0o771),
            (format!("{d}/misc_ce/{user}"), 0o711),
            (format!("{d}/misc_de/{user}"), 0o711),
        ];
        for (p, m) in per_user {
            if fs_prepare_dir(&*self.fs, &p, m, uid, uid) != 0 {
                return Err(error_code(libc::EIO, format!("Failed to prepare {p}")));
            }
        }
        if !self.ensure_config_user_dirs(user) {
            return Err(error_code(libc::EIO, format!("Failed to ensure dirs for {user}")));
        }
        Ok(())
    }

    // -- users ---------------------------------------------------------------------------------

    /// `createUserData`: only the DE, internal-volume case does anything (`/data/misc/user/<id>`).
    pub fn create_user_data(&self, uuid: Option<&str>, user_id: i32, _user_serial: i32, flags: i32) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        let user = user_id as u32;
        self.with_user_write(user, || {
            if flags & FLAG_STORAGE_DE != 0 && uuid.is_none() && !self.ensure_config_user_dirs(user) {
                return Err(error_code(libc::EIO, format!("Failed to ensure dirs for {user_id}")));
            }
            Ok(())
        })
    }

    /// `findDataMediaPath`: `/data/media/<user>`, through the storage mount of `/data/media` if any.
    fn find_data_media_path(&self, uuid: Option<&str>, user: u32) -> String {
        let path = format!("{}/media", self.layout.data_path(uuid));
        let resolved = self.storage_mounts.lock().unwrap().get(&path).filter(|r| !r.is_empty()).cloned();
        format!("{}/{}", resolved.unwrap_or(path), user)
    }

    /// `destroyUserData`: contents of the user's `user_de`/`user` dirs (vold owns the dirs
    /// themselves), SDK sandbox dirs, the legacy misc and profile dirs, the user's media.
    pub fn destroy_user_data(&self, uuid: Option<&str>, user_id: i32, flags: i32) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        let user = user_id as u32;
        self.with_user_write(user, || {
            let fs = &*self.fs;
            let mut res = Ok(());
            let fail = |msg: String, res: &mut Res<()>| *res = Err(error_code(libc::EIO, msg));
            if flags & FLAG_STORAGE_DE != 0 {
                let path = self.layout.user_de_path(uuid, user);
                if delete_dir_contents(fs, &path, true) != 0 {
                    fail(format!("Failed to delete contents of {path}"), &mut res);
                }
                let sdk = self.layout.sdk_sandbox_path(uuid, false, user);
                if delete_dir_contents_and_dir(fs, &sdk, true) != 0 {
                    fail(format!("Failed to delete {sdk}"), &mut res);
                }
                if uuid.is_none() {
                    for p in [self.layout.misc_legacy_path(user), self.layout.primary_cur_profile_dir(user)] {
                        if delete_dir_contents_and_dir(fs, &p, true) != 0 {
                            fail(format!("Failed to delete {p}"), &mut res);
                        }
                    }
                }
            }
            if flags & FLAG_STORAGE_CE != 0 {
                let path = self.user_ce_path(uuid, user);
                if delete_dir_contents(fs, &path, true) != 0 {
                    fail(format!("Failed to delete contents of {path}"), &mut res);
                }
                let sdk = self.layout.sdk_sandbox_path(uuid, true, user);
                if delete_dir_contents_and_dir(fs, &sdk, true) != 0 {
                    fail(format!("Failed to delete {sdk}"), &mut res);
                }
                let media = self.find_data_media_path(uuid, user);
                if delete_dir_contents(fs, &media, true) != 0 {
                    fail(format!("Failed to delete contents of {media}"), &mut res);
                }
            }
            res
        })
    }

    /// `setFirstBoot`: marks that project ids may be used; quota is unsupported here, so nothing
    /// to do.
    pub fn set_first_boot(&self) -> Res<()> {
        Ok(())
    }

    // -- app data --------------------------------------------------------------------------------

    /// `chown_app_dir`: the app changed uid; re-own everything it owned (`cache`/`code_cache`
    /// subtrees get the cache gid).
    fn chown_app_dir(&self, path: &str, uid: u32, previous_uid: u32, cache_gid: u32) -> bool {
        fn walk(this: &Installd, p: &str, level: u32, name: &str, in_cache: bool, uid: u32, prev: u32, cg: u32) {
            let Ok(st) = this.fs.lstat(p) else { return };
            let cache = in_cache || (level == 1 && st.is_dir() && (name == "cache" || name == "code_cache"));
            if st.uid == prev {
                let _ = this.fs.lchown(p, Some(uid), Some(if cache { cg } else { uid }));
            }
            if st.is_dir()
                && let Ok(entries) = this.fs.read_dir(p)
            {
                for e in entries {
                    walk(this, &format!("{p}/{}", e.name), level + 1, &e.name, cache, uid, prev, cg);
                }
            }
        }
        if self.fs.lstat(path).is_err() {
            return false;
        }
        walk(self, path, 0, "", false, uid, previous_uid, cache_gid);
        true
    }

    /// `chown_app_profile_dir`.
    fn chown_app_profile_dir(&self, pkg: &str, app_id: u32, user: u32) {
        let uid = multiuser_get_uid(user, app_id);
        let Some(shared) = multiuser_get_shared_gid(user, app_id) else { return };
        fn walk(fs: &dyn Fs, p: &str, uid: u32, gid: u32) {
            let Ok(st) = fs.lstat(p) else { return };
            let _ = fs.lchown(p, Some(uid), Some(gid));
            if st.is_dir()
                && let Ok(entries) = fs.read_dir(p)
            {
                for e in entries {
                    walk(fs, &format!("{p}/{}", e.name), uid, gid);
                }
            }
        }
        walk(&*self.fs, &self.layout.primary_current_profile_package_dir(user, pkg), uid, uid);
        let rp = self.layout.primary_reference_profile_package_dir(pkg);
        if self.fs.lstat(&rp).is_ok() {
            let _ = self.fs.chown(&rp, Some(AID_SYSTEM), Some(shared));
            if let Ok(entries) = self.fs.read_dir(&rp) {
                for e in entries {
                    walk(&*self.fs, &format!("{rp}/{}", e.name), shared, shared);
                }
            }
        }
    }

    /// `prepare_app_profile_dir`: `cur/<user>/<pkg>` (0700, app) and `ref/<pkg>` (0770, system +
    /// the app's shared gid, which is what dex2oat/profman run as).
    fn prepare_app_profile_dir(&self, pkg: &str, app_id: u32, user: u32) -> bool {
        let uid = multiuser_get_uid(user, app_id);
        let Some(shared) = multiuser_get_shared_gid(user, app_id) else { return true };
        let cur = self.layout.primary_current_profile_package_dir(user, pkg);
        if fs_prepare_dir_strict(&*self.fs, &cur, 0o700, uid, uid) != 0 {
            return false;
        }
        let rf = self.layout.primary_reference_profile_package_dir(pkg);
        fs_prepare_dir(&*self.fs, &rf, 0o770, AID_SYSTEM, shared) == 0
    }

    /// `createAppDataDirs`: the app dir plus its `cache` and `code_cache`.
    fn create_app_data_dirs(
        &self,
        path: &str,
        uid: u32,
        gid: u32,
        previous_uid: Option<u32>,
        cache_gid: u32,
        target_mode: u32,
    ) -> Res<()> {
        let parent_exists = self.fs.stat(path).is_ok();
        if parent_exists
            && let Some(prev) = previous_uid
            && prev != uid
            && !self.chown_app_dir(path, uid, prev, cache_gid)
        {
            return Err(error_code(libc::EIO, format!("Failed to chown {path}")));
        }
        if fs_prepare_dir_strict(&*self.fs, path, target_mode, uid, gid) != 0
            || prepare_app_cache_dir(&*self.fs, path, "cache", CACHE_DIR_MODE, uid, cache_gid) != 0
            || prepare_app_cache_dir(&*self.fs, path, "code_cache", CACHE_DIR_MODE, uid, cache_gid) != 0
        {
            return Err(error_code(libc::EIO, format!("Failed to prepare {path}")));
        }
        Ok(())
    }

    /// `createAppDataLocked`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_app_data_locked(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        user_id: i32,
        flags: i32,
        app_id: i32,
        previous_app_id: i32,
        target_sdk: i32,
    ) -> AppDataOutcome {
        let mut out = AppDataOutcome { status: Ok(()), ce_data_inode: -1, de_data_inode: -1 };
        let r = (|| -> Res<()> {
            check_user(user_id)?;
            check_uuid(uuid)?;
            check_package_name(pkg)?;
            let user = user_id as u32;
            let spec = app_dir_spec(user, app_id as u32, target_sdk);
            // If previousAppId > 0, an app is changing its app ID
            let previous_uid = (previous_app_id > 0).then(|| multiuser_get_uid(user, previous_app_id as u32));

            if flags & FLAG_STORAGE_CE != 0 {
                let path = self.ce_pkg_path(uuid, user, pkg);
                self.create_app_data_dirs(&path, spec.uid, spec.gid, previous_uid, spec.cache_gid, spec.target_mode)?;
                // Remember the inodes of the cache dirs so that they can be cleared while CE storage
                // is locked.
                self.write_path_inode(&path, "cache", XATTR_INODE_CACHE)?;
                self.write_path_inode(&path, "code_cache", XATTR_INODE_CODE_CACHE)?;
                out.ce_data_inode = self.path_inode(&path)?;
            }
            if flags & FLAG_STORAGE_DE != 0 {
                let path = self.de_pkg_path(uuid, user, pkg);
                self.create_app_data_dirs(&path, spec.uid, spec.gid, previous_uid, spec.cache_gid, spec.target_mode)?;
                if let Some(prev) = previous_uid
                    && prev != spec.uid
                {
                    self.chown_app_profile_dir(pkg, app_id as u32, user);
                }
                if !self.prepare_app_profile_dir(pkg, app_id as u32, user) {
                    return Err(error_code(libc::EIO, format!("Failed to prepare profiles for {pkg}")));
                }
                out.de_data_inode = self.path_inode(&path)?;
            }
            if flags & FLAG_STORAGE_SDK != 0 {
                // Safe to ignore: it can be retried through reconcileSdkData.
                let _ = self.create_sdk_sandbox_data_package_directory(uuid, pkg, user, app_id as u32, flags);
            } else {
                // The package does not need SDK storage: remove it.
                let _ = self.destroy_sdk_sandbox_data_package_directory(uuid, pkg, user, flags);
            }
            Ok(())
        })();
        out.status = r;
        out
    }

    /// `createAppData(uuid, packageName, userId, flags, appId, previousAppId, seInfo,
    /// targetSdkVersion, ...)`: creates the CE and/or DE data dirs of an app (and its
    /// profile dirs), returning the inodes of the dirs created.
    #[allow(clippy::too_many_arguments)]
    pub fn create_app_data_full(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        user_id: i32,
        flags: i32,
        app_id: i32,
        previous_app_id: i32,
        target_sdk: i32,
    ) -> AppDataOutcome {
        if let Err(e) = check_user(user_id).and_then(|_| check_uuid(uuid)).and_then(|_| check_package_name(pkg)) {
            return AppDataOutcome { status: Err(e), ce_data_inode: -1, de_data_inode: -1 };
        }
        self.with_pkg_user(pkg, user_id as u32, || {
            self.create_app_data_locked(uuid, pkg, user_id, flags, app_id, previous_app_id, target_sdk)
        })
    }

    /// `createAppData(args)`: errors are reported *in* the result (`exceptionCode`,
    /// `exceptionMessage`) with an OK binder status; only an invalid `userId` fails the call.
    pub fn create_app_data(&self, a: &CreateAppDataArgs) -> Res<CreateAppDataResult> {
        check_user(a.user_id)?;
        let o = self.create_app_data_full(
            a.uuid.as_deref(),
            &a.package_name,
            a.user_id,
            a.flags,
            a.app_id,
            a.previous_app_id,
            a.target_sdk_version,
        );
        let (code, message) = match &o.status {
            Ok(()) => (0, String::new()),
            Err(e) => (e.exception_code().unwrap_or(-1), status_message(e)),
        };
        Ok(CreateAppDataResult {
            ce_data_inode: o.ce_data_inode,
            de_data_inode: o.de_data_inode,
            exception_code: code,
            exception_message: message,
        })
    }

    /// `createAppDataBatched`.
    pub fn create_app_data_batched(&self, args: &[CreateAppDataArgs]) -> Res<Vec<CreateAppDataResult>> {
        for a in args {
            check_user(a.user_id)?;
        }
        args.iter().map(|a| self.create_app_data(a)).collect()
    }

    // -- SDK sandbox -----------------------------------------------------------------------------

    /// `createSdkSandboxDataPackageDirectory`: `/data/misc_{ce,de}/<user>/sdksandbox/<pkg>` (0751 system).
    fn create_sdk_sandbox_data_package_directory(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        user: u32,
        app_id: u32,
        flags: i32,
    ) -> Res<()> {
        if multiuser_get_sdk_sandbox_uid(user, app_id).is_none() {
            return Ok(()); // no valid sdk sandbox process for this app
        }
        for (flag, ce) in [(FLAG_STORAGE_CE, true), (FLAG_STORAGE_DE, false)] {
            if flags & flag == 0 {
                continue;
            }
            let p = self.layout.sdk_sandbox_package_path(uuid, ce, user, pkg);
            if fs_prepare_dir_strict(&*self.fs, &p, 0o751, AID_SYSTEM, AID_SYSTEM) != 0 {
                return Err(error_code(libc::EIO, format!("Failed to prepare {p}")));
            }
        }
        Ok(())
    }

    /// `destroySdkSandboxDataPackageDirectory`.
    fn destroy_sdk_sandbox_data_package_directory(&self, uuid: Option<&str>, pkg: &str, user: u32, flags: i32) -> Res<()> {
        let mut res = Ok(());
        for (flag, ce) in [(FLAG_STORAGE_CE, true), (FLAG_STORAGE_DE, false)] {
            if flags & flag == 0 {
                continue;
            }
            let p = self.layout.sdk_sandbox_package_path(uuid, ce, user, pkg);
            if rename_delete_dir_contents_and_dir(&*self.fs, &p, true) != 0 {
                res = Err(error_code(libc::EIO, format!("Failed to delete {p}")));
            }
        }
        res
    }

    /// `clearSdkSandboxDataPackageDirectory`.
    fn clear_sdk_sandbox_data_package_directory(&self, uuid: Option<&str>, pkg: &str, user: u32, flags: i32) -> Res<()> {
        let mut res = Ok(());
        let suffix = cache_suffix(flags);
        for (flag, ce) in [(FLAG_STORAGE_CE, true), (FLAG_STORAGE_DE, false)] {
            if flags & flag == 0 {
                continue;
            }
            let app_path = self.layout.sdk_sandbox_package_path(uuid, ce, user, pkg);
            if !self.fs.exists(&app_path) {
                continue;
            }
            match subdirs(&*self.fs, &app_path) {
                Err(_) => res = Err(error_code(libc::EIO, format!("Failed to process subdirs for {app_path}"))),
                Ok(names) => {
                    for n in names {
                        let fp = format!("{app_path}/{n}{suffix}");
                        if delete_dir_contents(&*self.fs, &fp, true) != 0 {
                            res = Err(error_code(libc::EIO, format!("Failed to clear contents of {fp}")));
                        }
                    }
                }
            }
        }
        res
    }

    /// `reconcileSdkData`: make `.../sdksandbox/<pkg>/` contain exactly the per-SDK dirs `sub_dir_names`
    /// (each with `cache` and `code_cache`, owned by the sandbox uid, setgid 0700).
    pub fn reconcile_sdk_data(&self, a: &ReconcileSdkDataArgs) -> Res<()> {
        check_user(a.user_id)?;
        let uuid = a.uuid.as_deref();
        check_uuid(uuid)?;
        check_package_name(&a.package_name)?;
        let user = a.user_id as u32;
        let pkg = a.package_name.as_str();
        self.with_pkg_user(pkg, user, || {
            // Prepare the sdk package directory in case it's missing.
            self.create_sdk_sandbox_data_package_directory(uuid, pkg, user, a.app_id as u32, a.flags)?;
            let mut res = Ok(());
            for (flag, ce) in [(FLAG_STORAGE_CE, true), (FLAG_STORAGE_DE, false)] {
                if a.flags & flag == 0 {
                    continue;
                }
                let package_path = self.layout.sdk_sandbox_package_path(uuid, ce, user, pkg);
                // Remove existing sub-directories not referred to in sub_dir_names.
                match subdirs(&*self.fs, &package_path) {
                    Err(_) => {
                        res = Err(error_code(libc::EIO, format!("Failed to process subdirs for {package_path}")));
                        continue;
                    }
                    Ok(existing) => {
                        for n in existing {
                            if !a.sub_dir_names.contains(&n) {
                                let p = format!("{package_path}/{n}");
                                if delete_dir_contents_and_dir(&*self.fs, &p, false) != 0 {
                                    res = Err(error_code(libc::EIO, format!("Failed to delete {p}")));
                                }
                            }
                        }
                    }
                }
                for sub in &a.sub_dir_names {
                    let path = self.layout.sdk_sandbox_sdk_path(uuid, ce, user, pkg, sub);
                    let Some(cache_gid) = multiuser_get_cache_gid(user, a.app_id as u32) else {
                        return Err(exception(
                            rbbinder::status::EX_ILLEGAL_STATE,
                            "cacheGid cannot be -1 for sdk data",
                        ));
                    };
                    let sandbox = multiuser_get_sdk_sandbox_uid(user, a.app_id as u32).unwrap_or(0);
                    let prev = (a.previous_app_id > 0)
                        .then(|| multiuser_get_sdk_sandbox_uid(user, a.previous_app_id as u32))
                        .flatten();
                    // The app dir of an sdk: uid = sandbox uid, gid = nobody, 0700 | setgid.
                    if let Err(e) = self.create_app_data_dirs(&path, sandbox, AID_NOBODY, prev, cache_gid, 0o700 | 0o2000) {
                        res = Err(e);
                    }
                }
            }
            res
        })
    }

    // -- selinux (no-op) ---------------------------------------------------------------------------

    /// `restoreconAppData`: SELinux is not used; the arguments are validated and nothing else happens.
    pub fn restorecon_app_data(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        user_id: i32,
        _flags: i32,
        _app_id: i32,
        _se_info: &str,
    ) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        check_package_name(pkg)?;
        Ok(())
    }

    // -- migrate ---------------------------------------------------------------------------------

    /// `migrateAppData`: for apps that asked for device-encrypted default storage on a non-FBE
    /// device: make the requested one of CE/DE the default (`user.default` xattr), moving data.
    pub fn migrate_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        check_package_name(pkg)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || {
            let fs = &*self.fs;
            let ce = self.ce_pkg_path(uuid, user, pkg);
            let de = self.de_pkg_path(uuid, user, pkg);
            let has = |p: &str| matches!(fs.getxattr(p, XATTR_DEFAULT), Ok(Some(_)));
            // If neither directory is marked as default, assume CE is default.
            if !has(&ce) && !has(&de) {
                fs.setxattr(&ce, XATTR_DEFAULT, &[]).map_err(|e| error_io(&e, format!("Failed to mark default storage {ce}")))?;
            }
            let (target, source) = if flags & FLAG_STORAGE_DE != 0 { (de, ce) } else { (ce, de) };
            if !has(&target) {
                if delete_dir_contents_and_dir(fs, &target, false) != 0 {
                    return Err(error_code(libc::EIO, format!("Failed to delete {target}")));
                }
                fs.rename(&source, &target)
                    .map_err(|e| error_io(&e, format!("Failed to rename {source} to {target}")))?;
            }
            Ok(())
        })
    }

    // -- clear / destroy ----------------------------------------------------------------------------

    /// The external-storage roots (`/mnt/runtime/default/<vol>[/<user>]`) clearAppData/destroyAppData
    /// operate on, from the mounts found by `invalidateMounts`.
    fn external_roots(&self, user: u32) -> Vec<String> {
        let fuse = self.props.get_bool("persist.sys.fuse", false);
        let mut out = Vec::new();
        for (source, target) in self.storage_mounts.lock().unwrap().iter() {
            let mut ext = target.clone();
            if fuse {
                if is_pass_through_emulated(&ext) {
                    ext = format!("{ext}/{user}");
                }
            } else if !source.starts_with("/mnt/media_rw/") {
                ext = format!("{ext}/{user}");
            } else if user != 0 {
                continue; // TODO in the original: devices mounted under secondary users
            }
            out.push(ext);
        }
        out
    }

    /// `clearAppData`: empty the CE/DE (or just `cache` / `code_cache`) dirs of an app, and its
    /// external storage and SDK sandbox ones.
    pub fn clear_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32, ce_data_inode: i64) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        check_package_name(pkg)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || self.clear_app_data_locked(uuid, pkg, user, flags, ce_data_inode))
    }

    pub(crate) fn clear_app_data_locked(&self, uuid: Option<&str>, pkg: &str, user: u32, flags: i32, ce_inode: i64) -> Res<()> {
        let fs = &*self.fs;
        let mut res = Ok(());
        if flags & FLAG_STORAGE_CE != 0 {
            let mut path = self.ce_pkg_path_inode(uuid, user, pkg, ce_inode);
            if flags & FLAG_CLEAR_CACHE_ONLY != 0 {
                path = self.read_path_inode(&path, "cache", XATTR_INODE_CACHE);
            } else if flags & FLAG_CLEAR_CODE_CACHE_ONLY != 0 {
                path = self.read_path_inode(&path, "code_cache", XATTR_INODE_CODE_CACHE);
            }
            if fs.exists(&path) {
                if delete_dir_contents(fs, &path, false) != 0 {
                    res = Err(error_code(libc::EIO, format!("Failed to delete contents of {path}")));
                } else if flags & (FLAG_CLEAR_CACHE_ONLY | FLAG_CLEAR_CODE_CACHE_ONLY) == 0 {
                    self.remove_path_xattr(&path, XATTR_INODE_CACHE);
                    self.remove_path_xattr(&path, XATTR_INODE_CODE_CACHE);
                }
            }
        }
        if flags & FLAG_STORAGE_DE != 0 {
            let path = format!("{}{}", self.de_pkg_path(uuid, user, pkg), cache_suffix(flags));
            if fs.exists(&path) && delete_dir_contents(fs, &path, false) != 0 {
                res = Err(error_code(libc::EIO, format!("Failed to delete contents of {path}")));
            }
        }
        if flags & FLAG_STORAGE_EXTERNAL != 0 {
            for ext in self.external_roots(user) {
                let mut paths = Vec::new();
                if flags & FLAG_CLEAR_CACHE_ONLY != 0 {
                    paths.push(format!("{ext}/Android/data/{pkg}/cache"));
                } else if flags & FLAG_CLEAR_CODE_CACHE_ONLY != 0 {
                    // no code cache on shared storage
                } else {
                    // Everything on shared storage, but not the OBBs (removed on uninstall only).
                    paths.push(format!("{ext}/Android/data/{pkg}"));
                    paths.push(format!("{ext}/Android/media/{pkg}"));
                }
                for p in paths {
                    if delete_dir_contents(fs, &p, true) != 0 {
                        res = Err(error_code(libc::EIO, format!("Failed to delete contents of {p}")));
                    }
                }
            }
        }
        if let Err(e) = self.clear_sdk_sandbox_data_package_directory(uuid, pkg, user, flags) {
            res = Err(e);
        }
        res
    }

    /// `destroyAppData`: removes an app's data for good (rename + delete, so the app can be
    /// reinstalled immediately), its ART profiles (unless asked to keep them), external and SDK dirs.
    pub fn destroy_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32, ce_data_inode: i64) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        check_package_name(pkg)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || {
            let fs = &*self.fs;
            let mut res = Ok(());
            if flags & FLAG_STORAGE_CE != 0 {
                let path = self.ce_pkg_path_inode(uuid, user, pkg, ce_data_inode);
                if rename_delete_dir_contents_and_dir(fs, &path, true) != 0 {
                    res = Err(error_code(libc::EIO, format!("Failed to delete {path}")));
                }
            }
            if flags & FLAG_STORAGE_DE != 0 {
                let path = self.de_pkg_path(uuid, user, pkg);
                if rename_delete_dir_contents_and_dir(fs, &path, true) != 0 {
                    res = Err(error_code(libc::EIO, format!("Failed to delete {path}")));
                }
                if flags & FLAG_CLEAR_APP_DATA_KEEP_ART_PROFILES == 0 {
                    self.destroy_app_current_profiles(pkg, user);
                    // TODO(calin) in the original: if the package is still installed by other
                    // users, keeping the reference profile would be better.
                    self.destroy_app_reference_profile(pkg);
                }
            }
            if flags & FLAG_STORAGE_EXTERNAL != 0 {
                for ext in self.external_roots(user) {
                    for p in [
                        format!("{ext}/Android/data/{pkg}"),
                        format!("{ext}/Android/media/{pkg}"),
                        format!("{ext}/Android/obb/{pkg}"),
                    ] {
                        if delete_dir_contents_and_dir(fs, &p, true) != 0 {
                            res = Err(error_code(libc::EIO, format!("Failed to delete contents of {p}")));
                        }
                    }
                }
            }
            if let Err(e) = self.destroy_sdk_sandbox_data_package_directory(uuid, pkg, user, flags) {
                res = Err(e);
            }
            res
        })
    }

    pub(crate) fn destroy_app_current_profiles(&self, pkg: &str, user: u32) -> i32 {
        delete_dir_contents_and_dir(&*self.fs, &self.layout.primary_current_profile_package_dir(user, pkg), true)
    }
    pub(crate) fn destroy_app_reference_profile(&self, pkg: &str) -> i32 {
        delete_dir_contents_and_dir(&*self.fs, &self.layout.primary_reference_profile_package_dir(pkg), true)
    }

    // -- fixup -----------------------------------------------------------------------------------

    /// `fixupAppData`: after a platform upgrade moved the gid conventions, walk every app dir of
    /// every user: files under `cache`/`code_cache` get the cache gid, all the others the app gid
    /// (only repairing gids that already belong to the app). `FLAG_FORCE` revisits matching trees.
    pub fn fixup_app_data(&self, uuid: Option<&str>, flags: i32) -> Res<()> {
        check_uuid(uuid)?;
        for user in get_known_users(&*self.fs, &self.layout, uuid) {
            self.with_user_write(user, || {
                for root in [self.user_ce_path(uuid, user), self.layout.user_de_path(uuid, user)] {
                    self.fixup_root(&root, flags & FLAG_FORCE != 0);
                }
            });
        }
        Ok(())
    }

    fn fixup_root(&self, root: &str, force: bool) {
        let Ok(entries) = self.fs.read_dir(root) else { return };
        for e in entries {
            if e.ftype != FileType::Dir {
                continue;
            }
            let pkg_path = format!("{root}/{}", e.name);
            let Ok(pst) = self.fs.lstat(&pkg_path) else { continue };
            // Track down the inodes of the cache directories.
            let inode_of = |x: &str| -> u64 {
                match self.fs.getxattr(&pkg_path, x) {
                    Ok(Some(v)) => <[u8; 8]>::try_from(v.as_slice()).map(u64::from_ne_bytes).unwrap_or(0),
                    _ => 0,
                }
            };
            let (ic, icc) = (inode_of(XATTR_INODE_CACHE), inode_of(XATTR_INODE_CODE_CACHE));
            let Ok(children) = self.fs.read_dir(&pkg_path) else { continue };
            for c in children {
                // Figure out the expected gid of each child.
                let is_cache = c.ino == ic || c.ino == icc || c.name == "cache" || c.name == "code_cache";
                let expected = if is_cache { cache_gid_or_uid(pst.uid) } else { pst.uid };
                self.fixup_node(&format!("{pkg_path}/{}", c.name), pst.uid, expected, force);
            }
        }
    }

    /// One node at level >= 2 (`parent_uid`: the uid of the *parent directory*, as in the original).
    fn fixup_node(&self, path: &str, parent_uid: u32, expected: u32, force: bool) {
        let Ok(st) = self.fs.lstat(path) else { return };
        let uid = parent_uid;
        let cache_gid = cache_gid_or_uid(uid);
        let actual = st.gid;
        let fixable = actual != expected && (actual == uid || actual == cache_gid);
        if actual == expected && !force {
            return; // skip the whole subtree
        }
        if st.is_dir()
            && let Ok(children) = self.fs.read_dir(path)
        {
            for c in children {
                self.fixup_node(&format!("{path}/{}", c.name), st.uid, expected, force);
            }
        }
        if !fixable {
            return; // equal (forced) or a "shady" gid transition: leave alone
        }
        match st.ftype {
            FileType::Dir => {
                // If we're moving towards the cache gid, we need the setgid bit.
                if expected == cache_gid {
                    let _ = self.fs.chmod(path, 0o2771);
                }
                let _ = self.fs.chown(path, None, Some(expected));
            }
            FileType::File => {
                let _ = self.fs.chown(path, None, Some(expected));
            }
            FileType::Symlink => {
                let _ = self.fs.lchown(path, None, Some(expected));
            }
            FileType::Other => {}
        }
    }

    // -- move ------------------------------------------------------------------------------------

    /// `moveCompleteApp`: copy an app's code and data (all known users) from one volume to another.
    /// On failure everything copied so far is deleted again; on success the old copy stays (the
    /// framework deletes it after persisting the new location).
    #[allow(clippy::too_many_arguments)]
    pub fn move_complete_app(
        &self,
        from_uuid: Option<&str>,
        to_uuid: Option<&str>,
        pkg: &str,
        app_id: i32,
        _se_info: &str,
        target_sdk: i32,
        from_code_path: &str,
    ) -> Res<()> {
        check_uuid(from_uuid)?;
        check_uuid(to_uuid)?;
        check_package_name(pkg)?;
        let users = get_known_users(&*self.fs, &self.layout, from_uuid);
        // lock order: users ascending, then the package
        self.with_users_write(&users, || {
            self.with_pkg(pkg, || {
                self.move_complete_app_locked(from_uuid, to_uuid, pkg, app_id, target_sdk, from_code_path, &users)
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn move_complete_app_locked(
        &self,
        from_uuid: Option<&str>,
        to_uuid: Option<&str>,
        pkg: &str,
        app_id: i32,
        target_sdk: i32,
        from_code_path: &str,
        users: &[u32],
    ) -> Res<()> {
        let fs = &*self.fs;
        let to_app_parent = self.layout.data_app_path(to_uuid);
        let to_app = format!("{to_app_parent}/{}", crate::fs::path_name(from_code_path.trim_end_matches('/')));
        let attempt = || -> Res<()> {
            // Copy the app.
            copy_tree_into(fs, from_code_path, &to_app_parent)
                .map_err(|e| error_code(e, format!("Failed copying {from_code_path} to {to_app}")))?;
            // Copy private data for all known users.
            for &user in users {
                let from_ce = self.ce_pkg_path(from_uuid, user, pkg);
                if !fs.exists(&from_ce) {
                    continue; // data source may not exist for all users
                }
                let o = self.create_app_data_locked(to_uuid, pkg, user as i32, FLAG_STORAGE_CE | FLAG_STORAGE_DE, app_id, -1, target_sdk);
                if o.status.is_err() {
                    return Err(error_code(libc::EIO, "Failed to create package target"));
                }
                let from = self.de_pkg_path(from_uuid, user, pkg);
                let to = self.layout.user_de_path(to_uuid, user);
                copy_tree_into(fs, &from, &to).map_err(|e| error_code(e, format!("Failed copying {from} to {to}")))?;
                let from = from_ce.clone();
                let to = self.user_ce_path(to_uuid, user);
                copy_tree_into(fs, &from, &to).map_err(|e| error_code(e, format!("Failed copying {from} to {to}")))?;
            }
            // Copy sdk data for all known users.
            for &user in users {
                for ce in [true, false] {
                    let from = self.layout.sdk_sandbox_package_path(from_uuid, ce, user, pkg);
                    if !fs.exists(&from) {
                        continue;
                    }
                    let to = self.layout.sdk_sandbox_path(to_uuid, ce, user);
                    copy_tree_into(fs, &from, &to).map_err(|e| error_code(e, format!("Failed copying {from} to {to}")))?;
                }
            }
            Ok(())
        };
        let r = attempt();
        if r.is_err() {
            // Nuke everything we might have already copied.
            delete_dir(fs, &to_app, true, None, false);
            for &user in users {
                delete_dir(fs, &self.de_pkg_path(to_uuid, user, pkg), true, None, false);
                delete_dir(fs, &self.ce_pkg_path(to_uuid, user, pkg), true, None, false);
                for ce in [true, false] {
                    delete_dir(fs, &self.layout.sdk_sandbox_package_path(to_uuid, ce, user, pkg), true, None, false);
                }
            }
        }
        r
    }

    // -- quotas ----------------------------------------------------------------------------------

    /// `setAppQuota`: the cache quota `freeCache` measures the uid against.
    pub fn set_app_quota(&self, uuid: Option<&str>, user_id: i32, app_id: i32, cache_quota: i64) -> Res<()> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        let uid = multiuser_get_uid(user_id as u32, app_id as u32);
        self.cache_quotas.lock().unwrap().insert(uid, cache_quota);
        Ok(())
    }

    /// `isQuotaSupported`: never (no project quotas / quotactl). The size queries use the manual
    /// tree walk, `freeCache` the manual cache measurement.
    pub fn is_quota_supported(&self, _uuid: Option<&str>) -> bool {
        false
    }

    // -- package dirs, links, oat dirs -------------------------------------------------------------

    /// `rmPackageDir`: remove the code dir of a package (rename + delete).
    pub fn rm_package_dir(&self, _pkg: &str, package_dir: &str) -> Res<()> {
        check_path(package_dir)?;
        if !self.layout.validate_apk_path(package_dir) {
            return Err(error_code(libc::EINVAL, format!("Invalid path {package_dir}")));
        }
        if rename_delete_dir_contents_and_dir(&*self.fs, package_dir, true) != 0 {
            return Err(error_code(libc::EIO, format!("Failed to delete {package_dir}")));
        }
        Ok(())
    }

    /// `linkNativeLibraryDirectory`: `<ce pkg dir>/lib` becomes a symlink to the app's native lib dir.
    pub fn link_native_library_directory(&self, uuid: Option<&str>, pkg: &str, native_lib_path32: &str, user_id: i32) -> Res<()> {
        check_uuid(uuid)?;
        check_package_name(pkg)?;
        check_path(native_lib_path32)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || {
            let fs = &*self.fs;
            let pkgdir = self.ce_pkg_path(uuid, user, pkg);
            let libsymlink = format!("{pkgdir}/lib");
            let s = fs.stat(&pkgdir).map_err(|e| error_io(&e, format!("Failed to stat {pkgdir}")))?;
            // temporarily make the dir ours to modify (chown install:install 0700), restore after
            fs.chown(&pkgdir, Some(AID_INSTALL), Some(AID_INSTALL)).map_err(|e| error_io(&e, format!("Failed to chown {pkgdir}")))?;
            let mut res: Res<()> = (|| {
                fs.chmod(&pkgdir, 0o700).map_err(|e| error_io(&e, format!("Failed to chmod {pkgdir}")))?;
                match fs.lstat(&libsymlink) {
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
                    Err(e) => return Err(error_io(&e, format!("Failed to stat {libsymlink}"))),
                    Ok(l) if l.is_dir() => {
                        if delete_dir_contents_and_dir(fs, &libsymlink, false) < 0 {
                            return Err(error_code(libc::EIO, format!("Failed to delete {libsymlink}")));
                        }
                    }
                    Ok(l) if l.is_symlink() => {
                        fs.unlink(&libsymlink).map_err(|e| error_io(&e, format!("Failed to unlink {libsymlink}")))?;
                    }
                    Ok(_) => {}
                }
                fs.symlink(native_lib_path32, &libsymlink)
                    .map_err(|e| error_io(&e, format!("Failed to symlink {libsymlink} to {native_lib_path32}")))
            })();
            if let Err(e) = fs.chmod(&pkgdir, s.mode) {
                res = res.and(Err(error_io(&e, format!("Failed to cleanup chmod {pkgdir}"))));
            }
            if let Err(e) = fs.chown(&pkgdir, Some(s.uid), Some(s.gid)) {
                res = res.and(Err(error_io(&e, format!("Failed to cleanup chown {pkgdir}"))));
            }
            res
        })
    }

    /// `createOatDirs`: `oat_dir` (0771 `system:install`... `rwxrwx--x`) and `oat_dir/<sub dirs>`,
    /// e.g. the `oat/arm64` dirs next to an apk.
    pub fn create_oat_dirs(&self, pkg: &str, oat_dir: &str, oat_sub_dirs: &[String]) -> Res<()> {
        check_package_name(pkg)?;
        check_path(oat_dir)?;
        self.with_pkg(pkg, || self.create_oat_dirs_locked(pkg, oat_dir, oat_sub_dirs))
    }

    /// `createOatDirs` with the package lock already held (dexopt calls it).
    pub(crate) fn create_oat_dirs_locked(&self, pkg: &str, oat_dir: &str, oat_sub_dirs: &[String]) -> Res<()> {
        check_package_name(pkg)?;
        check_path(oat_dir)?;
        if !self.layout.validate_apk_path(oat_dir) {
            return Err(error_code(libc::EINVAL, format!("Invalid path {oat_dir}")));
        }
        let mode = 0o771;
        if fs_prepare_dir(&*self.fs, oat_dir, mode, AID_SYSTEM, AID_INSTALL) != 0 {
            return Err(error_code(libc::EIO, format!("Failed to prepare {oat_dir}")));
        }
        for sub in oat_sub_dirs {
            if sub.starts_with('/') {
                return Err(error_code(libc::EINVAL, format!("Invalid oat sub directory {sub}")));
            }
            let mut cur = oat_dir.to_string();
            for comp in sub.split('/').filter(|c| !c.is_empty()) {
                cur = format!("{cur}/{comp}");
                check_path(&cur)?;
                if fs_prepare_dir(&*self.fs, &cur, mode, AID_SYSTEM, AID_INSTALL) != 0 {
                    return Err(error_code(libc::EIO, format!("Failed to prepare {cur}")));
                }
            }
        }
        Ok(())
    }

    /// `linkFile`: hard link `from_base/relative_path` to `to_base/relative_path` (both must be
    /// valid apk paths).
    pub fn link_file(&self, pkg: &str, relative_path: &str, from_base: &str, to_base: &str) -> Res<()> {
        check_package_name(pkg)?;
        check_path(from_base)?;
        check_path(to_base)?;
        self.with_pkg(pkg, || {
            let from = format!("{from_base}/{relative_path}");
            let to = format!("{to_base}/{relative_path}");
            if from.len() >= PKG_PATH_MAX || !self.layout.validate_apk_path_subdirs(&from) {
                return Err(error_code(libc::EINVAL, format!("Invalid from path {from}")));
            }
            if to.len() >= PKG_PATH_MAX || !self.layout.validate_apk_path_subdirs(&to) {
                return Err(error_code(libc::EINVAL, format!("Invalid to path {to}")));
            }
            self.fs.hard_link(&from, &to).map_err(|e| error_io(&e, format!("Failed to link from {from} to {to}")))
        })
    }

    /// `moveAb`: only meaningful for A/B OTA dexopt; installd's own implementation returns false
    /// too, which the binder layer reports as an error.
    pub fn move_ab(&self, pkg: &str, apk_path: &str, _isa: &str, output_path: &str) -> Res<()> {
        check_package_name(pkg)?;
        check_path(apk_path)?;
        check_path(output_path)?;
        Err(error_code(libc::EOPNOTSUPP, "moveAb is not supported"))
    }

    // -- cleanup -----------------------------------------------------------------------------------

    /// `cleanupInvalidPackageDirs`: delete directories under the user's CE/DE (and SDK sandbox) dirs
    /// that are leftovers of an interrupted delete (`==deleted==`) or are not valid package names.
    pub fn cleanup_invalid_package_dirs(&self, uuid: Option<&str>, user_id: i32, flags: i32) -> Res<()> {
        check_user(user_id)?;
        let user = user_id as u32;
        let mut roots = Vec::new();
        if flags & FLAG_STORAGE_CE != 0 {
            roots.push(self.user_ce_path(uuid, user));
            roots.push(self.layout.sdk_sandbox_path(uuid, true, user));
        }
        if flags & FLAG_STORAGE_DE != 0 {
            roots.push(self.layout.user_de_path(uuid, user));
            roots.push(self.layout.sdk_sandbox_path(uuid, false, user));
        }
        for root in roots {
            let Ok(names) = subdirs(&*self.fs, &root) else { continue };
            for n in names {
                if is_renamed_deleted_dir(&n) || !is_valid_filename(&n) || !is_valid_package_name(&n) {
                    let p = format!("{root}/{n}");
                    delete_dir_contents_and_dir(&*self.fs, &p, false);
                }
            }
        }
        Ok(())
    }

    /// `migrateLegacyObbData`: runs `/system/bin/migrate_legacy_obb_data` in installd; there is no
    /// legacy OBB data on a fresh Rubisco install, so nothing is done.
    pub fn migrate_legacy_obb_data(&self) -> Res<()> {
        Ok(())
    }

    // -- mounts ------------------------------------------------------------------------------------

    /// `invalidateMounts`: re-read the external storage mounts.
    pub fn invalidate_mounts(&self) -> Res<()> {
        let fuse = self.props.get_bool("persist.sys.fuse", false);
        let text = self.mounter.proc_mounts().map_err(|e| error_io(&e, "Failed to read mounts"))?;
        *self.storage_mounts.lock().unwrap() = parse_storage_mounts(&text, fuse);
        Ok(())
    }

    fn app_data_isolation_enabled(&self) -> bool {
        self.props.get_bool("persist.zygote.app_data_isolation", true)
    }

    /// `tryMountDataMirror`: bind-mount an adopted volume's CE, DE and misc dirs under `/data_mirror`.
    pub fn try_mount_data_mirror(&self, uuid: Option<&str>) -> Res<()> {
        check_uuid(uuid)?;
        if !self.app_data_isolation_enabled() {
            return Ok(());
        }
        let Some(uuid) = uuid else { return Err(error_code(libc::EINVAL, "Should not happen, mounting uuid == null")) };
        let fs = &*self.fs;
        let kinds = [("data_ce", "user"), ("data_de", "user_de"), ("misc_ce", "misc_ce"), ("misc_de", "misc_de")];
        let data = self.layout.data_path(Some(uuid));
        for (kind, _) in kinds {
            let m = self.layout.mirror_path(kind, uuid);
            if fs_prepare_dir(fs, &m, 0o511, AID_SYSTEM, AID_SYSTEM) != 0 {
                return Err(error_code(libc::EIO, format!("Failed to create {kind} mirror")));
            }
        }
        for (_, sub) in kinds {
            let src = format!("{data}/{sub}");
            if !fs.exists(&src) {
                return Err(error_code(libc::ENOENT, format!("Cannot access {sub} path: {src}")));
            }
        }
        let (ce_src, ce_mirror) = (format!("{data}/user"), self.layout.mirror_path("data_ce", uuid));
        let (a, b) = (fs.stat(&ce_src), fs.stat(&ce_mirror));
        if let (Ok(a), Ok(b)) = (a, b)
            && a.ino == b.ino
            && a.dev == b.dev
        {
            return Ok(()); // mounted already (prepareUserStorage calls this repeatedly)
        }
        for (kind, sub) in kinds {
            let (src, dst) = (format!("{data}/{sub}"), self.layout.mirror_path(kind, uuid));
            self.mounter.bind_mount(&src, &dst).map_err(|e| error_io(&e, format!("Failed to mount {dst}")))?;
        }
        Ok(())
    }

    /// `onPrivateVolumeRemoved`: undo the mirror mounts of a volume.
    pub fn on_private_volume_removed(&self, uuid: Option<&str>) -> Res<()> {
        check_uuid(uuid)?;
        if !self.app_data_isolation_enabled() {
            return Ok(());
        }
        let Some(uuid) = uuid else { return Ok(()) }; // the private volume failed to mount
        let mut res = Ok(());
        for kind in ["data_ce", "data_de", "misc_ce", "misc_de"] {
            let p = self.layout.mirror_path(kind, uuid);
            if let Err(e) = self.mounter.umount(&p)
                && e.raw_os_error() != Some(libc::ENOENT)
                && e.raw_os_error() != Some(libc::EINVAL)
            {
                res = Err(error_io(&e, format!("Failed to umount {p}")));
            }
            if delete_dir_contents_and_dir(&*self.fs, &p, true) != 0 {
                res = Err(error_code(libc::EIO, format!("Failed to delete {p}")));
            }
        }
        res
    }

    // -- snapshots ---------------------------------------------------------------------------------

    /// `snapshotAppData`: copy an app's DE/CE data (caches cleared first) into the user's rollback
    /// dir. Returns the inode of the CE snapshot dir (0 when CE was not snapshotted).
    pub fn snapshot_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, snapshot_id: i32, flags: i32) -> Res<i64> {
        check_user(user_id)?;
        check_uuid_test_or_null(uuid)?;
        check_package_name(pkg)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || {
            let fs = &*self.fs;
            let mut ce_inode = 0i64;
            let mut clear_de = false;
            let mut clear_ce = false;
            let result = (|| -> Res<()> {
                if flags & FLAG_STORAGE_DE != 0 {
                    let from = self.de_pkg_path(uuid, user, pkg);
                    let to = self.layout.de_rollback_path(uuid, user, snapshot_id);
                    let pkg_path = self.layout.de_rollback_package_path(uuid, user, snapshot_id, pkg);
                    if create_dir_if_needed(fs, &to, 0o700) != 0 {
                        return Err(error_code(-1, format!("Failed to create folder {to}")));
                    }
                    let rc = delete_dir_contents(fs, &pkg_path, true);
                    if rc != 0 {
                        return Err(error_code(rc, format!("Failed clearing existing snapshot {pkg_path}")));
                    }
                    if fs.exists(&from)
                        && let Err(e) = copy_tree_into(fs, &from, &to)
                    {
                        clear_de = true;
                        return Err(error_code(e, format!("Failed copying {from} to {to}")));
                    }
                }
                // The app may not have any data at all, in which case it's fine to skip.
                let from_ce = self.ce_pkg_path(uuid, user, pkg);
                if !fs.exists(&from_ce) {
                    return Ok(());
                }
                // caches are not part of the snapshot (failure to clear them is not fatal)
                let _ = self.clear_app_data_locked(uuid, pkg, user, flags | FLAG_CLEAR_CACHE_ONLY, 0);
                let _ = self.clear_app_data_locked(uuid, pkg, user, flags | FLAG_CLEAR_CODE_CACHE_ONLY, 0);
                if flags & FLAG_STORAGE_CE != 0 {
                    let to = self.layout.ce_rollback_path(uuid, user, snapshot_id);
                    let pkg_path = self.layout.ce_rollback_package_path(uuid, user, snapshot_id, pkg);
                    if create_dir_if_needed(fs, &to, 0o700) != 0 {
                        return Err(error_code(-1, format!("Failed to create folder {to}")));
                    }
                    let rc = delete_dir_contents(fs, &pkg_path, true);
                    if rc != 0 {
                        return Err(error_code(rc, format!("Failed clearing existing snapshot {pkg_path}")));
                    }
                    if let Err(e) = copy_tree_into(fs, &from_ce, &to) {
                        clear_ce = true;
                        return Err(error_code(e, format!("Failed copying {from_ce} to {to}")));
                    }
                    match fs.stat(&pkg_path) {
                        Ok(s) => ce_inode = s.ino as i64,
                        Err(e) => {
                            clear_ce = true;
                            return Err(error_io(&e, format!("Failed to get_path_inode for {pkg_path}")));
                        }
                    }
                }
                Ok(())
            })();
            if result.is_err() {
                if clear_de {
                    delete_dir_contents_and_dir(fs, &self.layout.de_rollback_package_path(uuid, user, snapshot_id, pkg), false);
                }
                if clear_ce {
                    delete_dir_contents_and_dir(fs, &self.layout.ce_rollback_package_path(uuid, user, snapshot_id, pkg), false);
                }
            }
            result.map(|_| ce_inode)
        })
    }

    /// `restoreAppDataSnapshot`: clear the app's data, then copy the snapshot back (deleting it).
    pub fn restore_app_data_snapshot(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        app_id: i32,
        se_info: &str,
        user_id: i32,
        snapshot_id: i32,
        flags: i32,
    ) -> Res<()> {
        check_user(user_id)?;
        check_uuid_test_or_null(uuid)?;
        check_package_name(pkg)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || {
            let fs = &*self.fs;
            let from_ce = self.layout.ce_rollback_package_path(uuid, user, snapshot_id, pkg);
            let from_de = self.layout.de_rollback_package_path(uuid, user, snapshot_id, pkg);
            let need_ce = flags & FLAG_STORAGE_CE != 0 && fs.exists(&from_ce);
            let need_de = flags & FLAG_STORAGE_DE != 0 && fs.exists(&from_de);
            if !need_ce && !need_de {
                return Ok(());
            }
            // Clear the app data first: leaving the app with no data is better than stale data.
            self.clear_app_data_locked(uuid, pkg, user, flags, 0)?;
            if need_ce {
                let to = self.user_ce_path(uuid, user);
                copy_tree_into(fs, &from_ce, &to).map_err(|e| error_code(e, format!("Failed copying {from_ce} to {to}")))?;
                delete_dir_contents_and_dir(fs, &from_ce, true);
            }
            if need_de {
                let to = self.layout.user_de_path(uuid, user);
                if let Err(e) = copy_tree_into(fs, &from_de, &to) {
                    if need_ce {
                        let ce_data = self.ce_pkg_path(uuid, user, pkg);
                        delete_dir_contents_and_dir(fs, &ce_data, false);
                    }
                    return Err(error_code(e, format!("Failed copying {from_de} to {to}")));
                }
                delete_dir_contents_and_dir(fs, &from_de, true);
            }
            // Finally, restore the SELinux label (no-op).
            self.restorecon_app_data(uuid, pkg, user_id, flags, app_id, se_info)
        })
    }

    /// `destroyAppDataSnapshot`.
    pub fn destroy_app_data_snapshot(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        user_id: i32,
        ce_snapshot_inode: i64,
        snapshot_id: i32,
        flags: i32,
    ) -> Res<()> {
        check_user(user_id)?;
        check_uuid_test_or_null(uuid)?;
        check_package_name(pkg)?;
        let user = user_id as u32;
        self.with_pkg_user(pkg, user, || {
            let fs = &*self.fs;
            if flags & FLAG_STORAGE_DE != 0 {
                let p = self.layout.de_rollback_package_path(uuid, user, snapshot_id, pkg);
                let rc = delete_dir_contents_and_dir(fs, &p, true);
                if rc != 0 {
                    return Err(error_code(rc, format!("Failed clearing snapshot {p}")));
                }
            }
            if flags & FLAG_STORAGE_CE != 0 {
                let fallback = self.layout.ce_rollback_package_path(uuid, user, snapshot_id, pkg);
                let p = self.resolve_by_inode(&self.layout.ce_rollback_path(uuid, user, snapshot_id), ce_snapshot_inode, fallback);
                let rc = delete_dir_contents_and_dir(fs, &p, true);
                if rc != 0 {
                    return Err(error_code(rc, format!("Failed clearing snapshot {p}")));
                }
            }
            Ok(())
        })
    }

    /// `destroyCeSnapshotsNotSpecified`: delete the CE snapshot dirs whose id is not in `retain`.
    pub fn destroy_ce_snapshots_not_specified(&self, uuid: Option<&str>, user_id: i32, retain: &[i32]) -> Res<()> {
        check_user(user_id)?;
        check_uuid_test_or_null(uuid)?;
        let user = user_id as u32;
        self.with_user_write(user, || {
            let base = self.layout.ce_rollback_base_path(uuid, user);
            let names = subdirs(&*self.fs, &base).map_err(|_| error_code(-1, format!("Failed to open rollback base dir {base}")))?;
            for n in names {
                if let Ok(id) = n.parse::<u32>()
                    && !retain.contains(&(id as i32))
                {
                    let p = self.layout.ce_rollback_path(uuid, user, id as i32);
                    let rc = delete_dir_contents_and_dir(&*self.fs, &p, true);
                    if rc != 0 {
                        return Err(error_code(rc, format!("Failed clearing snapshot {p}")));
                    }
                }
            }
            Ok(())
        })
    }
}

/// The `/cache` / `/code_cache` suffix selected by `FLAG_CLEAR_CACHE_ONLY` / `FLAG_CLEAR_CODE_CACHE_ONLY`.
fn cache_suffix(flags: i32) -> &'static str {
    if flags & FLAG_CLEAR_CACHE_ONLY != 0 {
        "/cache"
    } else if flags & FLAG_CLEAR_CODE_CACHE_ONLY != 0 {
        "/code_cache"
    } else {
        ""
    }
}

/// The message of a [`rbbinder::Status`] error (`exceptionMessage` of a `CreateAppDataResult`).
pub fn status_message(s: &rbbinder::Status) -> String {
    match s {
        rbbinder::Status::Exception { message, .. } | rbbinder::Status::ServiceSpecific { message, .. } => message.clone(),
        rbbinder::Status::Transport(t) => format!("transport error {t}"),
    }
}
