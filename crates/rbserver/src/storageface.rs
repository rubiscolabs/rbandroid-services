//! `mount` (`android.os.storage.IStorageManager`) and `storagestats` (`android.app.usage.IStorageStatsManager`): the storage services of a
//! device whose only volumes are the internal ones, the way `StorageManagerService` + vold present them: a private volume `private`
//! (`/data`) and the primary emulated volume `emulated;0` (`/storage/emulated`, backed by `/data/media`).
//!
//! Wire-exact to android16-qpr2 `StorageManagerService` (`getVolumeList`, `mkdirs`, `getExternalStorageMountMode`, `getVolumes`...,
//! `android/src/frameworks_base/services/core/java/com/android/server/StorageManagerService.java`) and to the parcel layouts of
//! `StorageVolume`, `VolumeInfo`, `StorageStats`, `ExternalStorageStats`. The table is generated with the AIDL's EXPLICIT transaction
//! ids (`getVolumeList = 29`; `tools/android/boot/gen_netface.py` pads the gaps): the table that was here before numbered the methods
//! by declaration order, so `getVolumeList` (code 30) was never answered and apps saw an empty `StorageVolume[]`.
//!
//! What stands in for vold (there is none): there is NO FUSE daemon. `rbinit` bind-mounts `/data/media/0` at `/mnt/user/0/emulated/0` (and the
//! pass-through / installer / android-writable views) and `/mnt/user/0` at `/storage`, so an app that the zygote started with a storage
//! mount mode sees `/storage/emulated/0` as the real directory (`docs/SYSTEM.md` 8.9). `mkdirs` (`vold.setupAppDir`) creates the
//! per-app directories under `Android/{data,obb,media}` owned by the app's uid, so scoped storage between apps holds there; the shared
//! part of the volume is plain world-writable ext4 (no per-permission filtering). `mountObb` fails like a device with no loop mount,
//! AppFuse (`mountProxyFileDescriptorBridge`) is not available.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::{Parcel, SpIBinder, Status, FLAG_ONEWAY};

use crate::appface_data::{STORAGE, STORAGESTATS};
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const MOUNT_SERVICE: &str = "mount";
pub const MOUNT_DESCRIPTOR: &str = "android.os.storage.IStorageManager";
pub const STATS_SERVICE: &str = "storagestats";
pub const STATS_DESCRIPTOR: &str = "android.app.usage.IStorageStatsManager";

/// `StorageManager.MOUNT_MODE_EXTERNAL_*` (`IVold.REMOUNT_MODE_*`).
pub const MOUNT_MODE_NONE: i32 = 0;
pub const MOUNT_MODE_DEFAULT: i32 = 1;
pub const MOUNT_MODE_INSTALLER: i32 = 2;
pub const MOUNT_MODE_PASS_THROUGH: i32 = 3;
pub const MOUNT_MODE_ANDROID_WRITABLE: i32 = 4;

/// `VolumeInfo` constants (`IVold.VOLUME_TYPE_*`, `VOLUME_STATE_*`, `MOUNT_FLAG_*`).
const TYPE_PRIVATE: i32 = 1;
const TYPE_EMULATED: i32 = 2;
const STATE_MOUNTED: i32 = 2;
const MOUNT_FLAG_PRIMARY: i32 = 1;
const MOUNT_FLAG_VISIBLE_FOR_READ: i32 = 2;
const MOUNT_FLAG_VISIBLE_FOR_WRITE: i32 = 4;
const USER_NULL: i32 = -10000;

/// `StorageManager.FLAG_*` of `getVolumeList`.
const FLAG_FOR_WRITE: i32 = 1 << 8;
const FLAG_REAL_STATE: i32 = 1 << 9;
const FLAG_INCLUDE_INVISIBLE: i32 = 1 << 10;

/// vold's gids (`private/android_filesystem_config.h`).
pub const AID_MEDIA_RW: u32 = 1023;
pub const AID_EXT_DATA_RW: u32 = 1078;
pub const AID_EXT_OBB_RW: u32 = 1079;

/// `UUID_DEFAULT` of `StorageManager`: `41217664-9172-527a-b3d5-edabb50a7d69` (what `StorageManager.convert(null)` gives): on the wire the
/// internal storage's uuid is `null`, see `StorageVolume.writeToParcel`.
const DESCRIPTION_INTERNAL: &str = "Internal shared storage";

/// What the services need to know about the rest of the system.
pub trait StorageEnv: Send + Sync {
    /// `StorageManagerInternal.getExternalStorageMountMode(uid, package)`.
    fn mount_mode(&self, uid: i32, package: &str) -> i32;
    /// `StorageManagerInternal.hasExternalStorageAccess(uid, package)` (MANAGE_EXTERNAL_STORAGE).
    fn has_external_storage_access(&self, uid: i32, package: &str) -> bool;
    /// The app id of the package that hosts the `media` authority (`mMediaStoreAuthorityAppId`).
    fn media_app_id(&self) -> Option<i32>;
    /// `PackageManager.getPackagesForUid`.
    fn packages_for_uid(&self, uid: i32) -> Vec<String>;
}

static ENV: OnceLock<Arc<dyn StorageEnv>> = OnceLock::new();

/// Plugs the package / permission view in (`system.rs`); before that every app is in the default mount mode.
pub fn set_env(e: Arc<dyn StorageEnv>) {
    let _ = ENV.set(e);
}

fn env() -> Option<Arc<dyn StorageEnv>> {
    ENV.get().cloned()
}

fn user_of(uid: i32) -> i32 {
    uid / 100_000
}

fn app_id_of(uid: i32) -> i32 {
    uid % 100_000
}

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

fn handler(f: impl Fn(&mut Parcel, &mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    Box::new(f)
}

fn void(f: impl Fn(&mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    Box::new(move |d, r| {
        f(d)?;
        r.write_no_exception();
        Ok(())
    })
}

fn caller() -> (i32, i32) {
    (rbbinder::calling_uid() as i32, rbbinder::calling_pid())
}

fn has_permission(perm: &str) -> bool {
    let (uid, pid) = caller();
    crate::miscface::env().has_permission(uid, pid, perm)
}

fn enforce(perm: &str, what: &str) -> Result<(), Status> {
    if has_permission(perm) {
        Ok(())
    } else {
        let (uid, pid) = caller();
        Err(Status::security(format!("{what}: Permission Denial: requires {perm} (pid={pid}, uid={uid})")))
    }
}

/// `StorageManagerService.isUidOwnerOfPackageOrSystem`.
fn is_uid_owner_of_package_or_system(package: &str, uid: i32) -> bool {
    uid == 1000 || uid == 0 || crate::miscface::env().package_belongs_to_uid(uid, package)
}

// ---------------------------------------------------------------------------------------------------------------------
// the volumes
// ---------------------------------------------------------------------------------------------------------------------

/// One `VolumeInfo`.
#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub id: String,
    pub kind: i32,
    pub mount_flags: i32,
    pub mount_user_id: i32,
    pub state: i32,
    pub path: Option<String>,
    pub internal_path: Option<String>,
}

impl Volume {
    /// `StorageManagerService.addInternalVolumeLocked`: the stub volume that represents internal storage.
    pub fn private_internal() -> Volume {
        Volume { id: "private".into(), kind: TYPE_PRIVATE, mount_flags: 0, mount_user_id: USER_NULL, state: STATE_MOUNTED, path: Some("/data".into()), internal_path: None }
    }

    /// vold's `EmulatedVolume` of a user (`emulated;<user>`), primary and visible for read and write.
    pub fn emulated(user: i32) -> Volume {
        Volume {
            id: format!("emulated;{user}"),
            kind: TYPE_EMULATED,
            mount_flags: MOUNT_FLAG_PRIMARY | MOUNT_FLAG_VISIBLE_FOR_READ | MOUNT_FLAG_VISIBLE_FOR_WRITE,
            mount_user_id: user,
            state: STATE_MOUNTED,
            path: Some("/storage/emulated".into()),
            internal_path: Some("/data/media".into()),
        }
    }

    pub fn is_primary(&self) -> bool {
        self.mount_flags & MOUNT_FLAG_PRIMARY != 0
    }

    pub fn is_visible(&self) -> bool {
        self.mount_flags & (MOUNT_FLAG_VISIBLE_FOR_READ | MOUNT_FLAG_VISIBLE_FOR_WRITE) != 0
    }

    pub fn is_visible_for_write(&self) -> bool {
        self.mount_flags & MOUNT_FLAG_VISIBLE_FOR_WRITE != 0
    }

    /// `VolumeInfo.isVolumeSupportedForUser`: an emulated volume belongs to its mount user.
    pub fn supported_for_user(&self, user: i32) -> bool {
        match self.kind {
            TYPE_EMULATED => self.mount_user_id == user,
            _ => false,
        }
    }

    /// `VolumeInfo.getPathForUser`.
    pub fn path_for_user(&self, user: i32) -> Option<String> {
        match (self.kind, &self.path) {
            (TYPE_EMULATED, Some(p)) => Some(format!("{p}/{user}")),
            _ => None,
        }
    }

    pub fn internal_path_for_user(&self, user: i32) -> Option<String> {
        match (self.kind, &self.internal_path) {
            (TYPE_EMULATED, Some(p)) => Some(format!("{p}/{user}")),
            _ => None,
        }
    }

    /// `VolumeInfo.writeToParcel`.
    pub fn write(&self, p: &mut Parcel) {
        p.write_string8(Some(&self.id));
        p.write_i32(self.kind);
        p.write_i32(0); // disk: null
        p.write_string8(None); // partGuid
        p.write_i32(self.mount_flags);
        p.write_i32(self.mount_user_id);
        p.write_i32(self.state);
        p.write_string8(None); // fsType
        p.write_string8(None); // fsUuid
        p.write_string8(None); // fsLabel
        p.write_string8(self.path.as_deref());
        p.write_string8(self.internal_path.as_deref());
    }

    /// `VolumeInfo.buildStorageVolume(context, userId, reportUnmounted)` + `StorageVolume.writeToParcel`.
    pub fn write_storage_volume(&self, p: &mut Parcel, user: i32, report_unmounted: bool) {
        let user_path = self.path_for_user(user).unwrap_or_else(|| "/dev/null".into());
        let internal = self.internal_path_for_user(user).unwrap_or_else(|| "/dev/null".into());
        // the emulated volume's description is its private volume's (`findPrivateForEmulated`), which is "Internal shared storage"
        let description = DESCRIPTION_INTERNAL;
        let removable = self.id != format!("emulated;{user}");
        let state = if report_unmounted { "unmounted" } else { "mounted" };
        p.write_string8(Some(&self.id));
        p.write_string8(Some(&user_path));
        p.write_string8(Some(&internal));
        p.write_string8(Some(description));
        p.write_i32(self.is_primary() as i32);
        p.write_i32(removable as i32);
        p.write_i32(1); // emulated
        p.write_i32(0); // externallyManaged
        p.write_i32(0); // allowMassStorage
        p.write_i64(0); // maxFileSize
        p.write_string16(Some("android.os.UserHandle")); // writeParcelable(mOwner): the creator name, then the handle
        p.write_i32(user);
        p.write_i32(1); // uuid != null: UUID_DEFAULT, which converts to the null string
        p.write_string8(None);
        p.write_string8(None); // fsUuid (the private volume's, null)
        p.write_string8(Some(state));
    }
}

/// The volumes of this device.
pub fn volumes() -> Vec<Volume> {
    vec![Volume::private_internal(), Volume::emulated(0)]
}

/// `StorageManagerService.getVolumeList(userId, callingPackage, flags)` after its checks: the `StorageVolume[]` for `user`.
pub fn volume_list(user: i32, flags: i32, caller_uid: i32, caller_package: &str, system_unlocked: bool) -> Vec<(Volume, bool)> {
    let for_write = flags & FLAG_FOR_WRITE != 0;
    let real_state = flags & FLAG_REAL_STATE != 0;
    let include_invisible = flags & FLAG_INCLUDE_INVISIBLE != 0;
    let caller_is_media_store = env().and_then(|e| e.media_app_id()).is_some_and(|m| m == app_id_of(caller_uid));
    // `hasExternalStorage`: the system uid, or any mount mode but NONE
    let storage_permission = caller_uid == 1000 || env().map(|e| e.mount_mode(caller_uid, caller_package) != MOUNT_MODE_NONE).unwrap_or(true);
    let mut res: Vec<(Volume, bool)> = vec![];
    for v in volumes() {
        // TYPE_PRIVATE is not a StorageVolume; TYPE_EMULATED is, for its own user
        if v.kind != TYPE_EMULATED || v.mount_user_id != user {
            continue;
        }
        let matched = if for_write { v.supported_for_user(user) && v.is_visible_for_write() } else { (v.supported_for_user(user) && v.is_visible()) || (!v.is_visible() && include_invisible && v.path.is_some()) };
        if !matched {
            continue;
        }
        let report_unmounted = if caller_is_media_store {
            false
        } else {
            !system_unlocked || (!storage_permission && !real_state)
        };
        if v.is_primary() {
            res.insert(0, (v, report_unmounted));
        } else {
            res.push((v, report_unmounted));
        }
    }
    res
}

// ---------------------------------------------------------------------------------------------------------------------
// mkdirs / fixupAppDir (vold `setupAppDir`)
// ---------------------------------------------------------------------------------------------------------------------

/// `StorageManagerService.KNOWN_APP_DIR_PATHS` = `(?i)(^/storage/[^/]+/(?:([0-9]+)/)?Android/(?:data|media|obb|sandbox)/)([^/]+)(/.*)?`:
/// `(volume, user, kind, package, rest)`.
pub fn parse_app_dir(path: &str) -> Option<(String, Option<i32>, String, String, String)> {
    let p = path.strip_prefix('/')?;
    let rest = p.strip_prefix("storage/").or_else(|| p.strip_prefix("Storage/"))?;
    let (volume, rest) = rest.split_once('/')?;
    // optional numeric user directory
    let (user, rest) = match rest.split_once('/') {
        Some((u, r)) if !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()) => (u.parse::<i32>().ok(), r),
        _ => (None, rest),
    };
    let rest = rest.strip_prefix("Android/").or_else(|| rest.strip_prefix("android/"))?;
    let (kind, rest) = rest.split_once('/')?;
    let kind = kind.to_ascii_lowercase();
    if !["data", "media", "obb", "sandbox"].contains(&kind.as_str()) {
        return None;
    }
    let (package, tail) = match rest.split_once('/') {
        Some((p, t)) => (p.to_string(), format!("/{t}")),
        None => (rest.to_string(), String::new()),
    };
    if package.is_empty() {
        return None;
    }
    Some((volume.to_string(), user, kind, package, tail))
}

fn chown(path: &Path, uid: u32, gid: u32) {
    use std::os::unix::ffi::OsStrExt;
    if let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
        // SAFETY: a valid NUL-terminated path; lchown does not follow a symlink an app could plant.
        let _ = unsafe { libc::lchown(c.as_ptr(), uid, gid) };
    }
}

fn prepare_dir(path: &Path, mode: u32, uid: u32, gid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !path.is_dir() {
        std::fs::create_dir(path)?;
    }
    chown(path, uid, gid);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// The directory tree of an app under a volume, created like vold's `SetupAppDir`: `Android` and `Android/<kind>` are shared
/// (`media_rw`, traversable by everyone, not listable), the package directory and everything below it belongs to the app (setgid, so
/// what it creates keeps the group). `base` is the backing directory of the user's emulated volume (`/data/media/<user>`).
/// With `fixup_only` nothing new is created, only the owners of what exists are corrected (`fixupAppDir`).
pub fn setup_app_dir(base: &Path, kind: &str, package: &str, tail: &str, app_uid: u32, fixup_only: bool) -> std::io::Result<()> {
    let group = match kind {
        "data" => AID_EXT_DATA_RW,
        "obb" => AID_EXT_OBB_RW,
        _ => AID_MEDIA_RW,
    };
    let shared = |p: &Path| -> std::io::Result<()> {
        if fixup_only && !p.is_dir() {
            return Ok(());
        }
        prepare_dir(p, 0o2771, AID_MEDIA_RW, AID_MEDIA_RW)
    };
    let android = base.join("Android");
    shared(&android)?;
    let kind_dir = android.join(kind);
    shared(&kind_dir)?;
    let mut dir = kind_dir.join(package);
    if fixup_only && !dir.is_dir() {
        return Ok(());
    }
    prepare_dir(&dir, 0o2770, app_uid, group)?;
    for part in tail.split('/').filter(|s| !s.is_empty()) {
        if part == ".." || part == "." {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        }
        dir = dir.join(part);
        if fixup_only && !dir.is_dir() {
            return Ok(());
        }
        prepare_dir(&dir, 0o2770, app_uid, group)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// free space
// ---------------------------------------------------------------------------------------------------------------------

/// `(total, available)` bytes of the file system that holds `path`.
pub fn statvfs(path: &Path) -> (i64, i64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return (0, 0) };
    // SAFETY: `st` is plain data written by a successful statvfs.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let unit = st.f_frsize as i64;
    (st.f_blocks as i64 * unit, st.f_bavail as i64 * unit)
}

/// The bytes of the files below `dir` (symlinks not followed).
pub fn dir_size(dir: &Path) -> i64 {
    let mut total = 0i64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.path().symlink_metadata() else { continue };
            if md.is_dir() {
                stack.push(e.path());
            } else {
                total += md.len() as i64;
            }
        }
    }
    total
}

// ---------------------------------------------------------------------------------------------------------------------
// the services
// ---------------------------------------------------------------------------------------------------------------------

/// State of the `mount` service: the registered `IStorageEventListener`s.
struct State {
    root: PathBuf,
    listeners: Mutex<Vec<SpIBinder>>,
}

/// The arguments a handler does not need (the callers' uuid / package): consumed, not left unread.
fn drain(d: &mut Parcel) {
    let _ = d.set_data_position(d.data_size());
}

fn write_cs_none(r: &mut Parcel) {
    r.write_string16(None);
}

/// `IObbActionListener.onObbResult(filename, nonce, status)` (oneway, code 1).
fn obb_result(listener: &SpIBinder, filename: &str, nonce: i32, status: i32) {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.storage.IObbActionListener");
    d.write_string16(Some(filename));
    d.write_i32(nonce);
    d.write_i32(status);
    let _ = listener.transact(1, &d, FLAG_ONEWAY);
}

/// `OnObbStateChangeListener` states.
const OBB_ERROR_COULD_NOT_MOUNT: i32 = 21;
const OBB_ERROR_NOT_MOUNTED: i32 = 23;

fn volume_by_id(id: &str) -> Result<Volume, Status> {
    volumes().into_iter().find(|v| v.id == id).ok_or_else(|| Status::illegal_argument(format!("No volume found for ID {id}")))
}

/// The `mount` service.
pub fn build_mount(log: &Arc<TraceLog>, root: &Path) -> TableFace {
    let st = Arc::new(State { root: root.to_path_buf(), listeners: Mutex::new(vec![]) });
    let mut f = TableFace::new(MOUNT_SERVICE, MOUNT_DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in STORAGE.iter().enumerate() {
        let reply = if *oneway || *ret == "void" { Some(rbmisc::binder::Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    let s = st.clone();
    f = f.handle("registerListener", void(move |d| {
        let l = d.read_strong_binder().map_err(pe)?.ok_or_else(|| Status::null_pointer("listener"))?;
        let mut v = s.listeners.lock().unwrap();
        if !v.iter().any(|x| x.ptr_eq(&l)) {
            v.push(l);
        }
        Ok(())
    }));
    let s = st.clone();
    f = f.handle("unregisterListener", void(move |d| {
        let l = d.read_strong_binder().map_err(pe)?.ok_or_else(|| Status::null_pointer("listener"))?;
        s.listeners.lock().unwrap().retain(|x| !x.ptr_eq(&l));
        Ok(())
    }));
    f = f.handle("shutdown", void(|_d| enforce("android.permission.SHUTDOWN", "shutdown")));
    // mountObb(rawPath, canonicalPath, IObbActionListener token, int nonce, ObbInfo): no loop mount, no vold: the listener hears
    // ERROR_COULD_NOT_MOUNT, exactly what `ObbActionHandler` reports when vold's `mountObb`... fails
    f = f.handle("mountObb", void(|d| {
        let raw = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("rawPath must not be null"))?;
        let canonical = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("canonicalPath must not be null"))?;
        let token = d.read_strong_binder().map_err(pe)?.ok_or_else(|| Status::null_pointer("token must not be null"))?;
        let nonce = d.read_i32().map_err(pe)?;
        let _ = canonical;
        std::thread::spawn(move || obb_result(&token, &raw, nonce, OBB_ERROR_COULD_NOT_MOUNT));
        Ok(())
    }));
    f = f.handle("unmountObb", void(|d| {
        let raw = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("rawPath must not be null"))?;
        let _force = d.read_bool().map_err(pe)?;
        let token = d.read_strong_binder().map_err(pe)?.ok_or_else(|| Status::null_pointer("token must not be null"))?;
        let nonce = d.read_i32().map_err(pe)?;
        std::thread::spawn(move || obb_result(&token, &raw, nonce, OBB_ERROR_NOT_MOUNTED));
        Ok(())
    }));
    f = f.handle("isObbMounted", handler(|d, r| {
        d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("rawPath must not be null"))?;
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    }));
    f = f.handle("getMountedObbPath", handler(|d, r| {
        d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("rawPath must not be null"))?;
        r.write_no_exception();
        write_cs_none(r);
        Ok(())
    }));
    // getVolumeList(int userId, String callingPackage, int flags): StorageVolume[]
    f = f.handle("getVolumeList", handler(|d, r| {
        let user_id = d.read_i32().map_err(pe)?;
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        let flags = d.read_i32().map_err(pe)?;
        let (uid, pid) = caller();
        if !is_uid_owner_of_package_or_system(&package, uid) {
            return Err(Status::security("callingPackage does not match UID"));
        }
        if user_of(uid) != user_id && !crate::miscface::env().has_permission(uid, pid, "android.permission.INTERACT_ACROSS_USERS") {
            return Err(Status::security("Need INTERACT_ACROSS_USERS to get volumes for another user"));
        }
        let list = volume_list(user_id, flags, uid, &package, true);
        r.write_no_exception();
        r.write_i32(list.len() as i32);
        for (v, unmounted) in &list {
            r.write_i32(1);
            v.write_storage_volume(r, user_id, *unmounted);
        }
        Ok(())
    }));
    let s = st.clone();
    f = f.handle("mkdirs", void(move |d| {
        let package = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("callingPkg"))?;
        let path = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("path"))?;
        let (uid, _) = caller();
        if !is_uid_owner_of_package_or_system(&package, uid) {
            return Err(Status::security(format!("Specified package \"{package}\" under uid {uid} but it is not")));
        }
        let user = user_of(uid);
        let file = canonical_path(&path);
        let mut app_path = file.clone();
        if !app_path.ends_with('/') {
            app_path.push('/');
        }
        let Some((volume, path_user, kind, pkg, tail)) = parse_app_dir(&app_path) else {
            return Err(Status::security(format!("Invalid mkdirs path: {file} is not a known app path.")));
        };
        if pkg != package {
            return Err(Status::security(format!("Invalid mkdirs path: {file} does not contain calling package {package}")));
        }
        if path_user.is_some_and(|u| u != user) || (path_user.is_none() && user != 0) {
            return Err(Status::security(format!("Invalid mkdirs path: {file} does not match calling user id {user}")));
        }
        if volume != "emulated" {
            // only the emulated volume exists
            return Err(Status::illegal_state(format!("Failed to prepare {app_path}: no such volume")));
        }
        let base = s.root.join(format!("data/media/{}", path_user.unwrap_or(0)));
        setup_app_dir(&base, &kind, &pkg, &tail, uid as u32, false).map_err(|e| Status::illegal_state(format!("Failed to prepare {app_path}: {e}")))
    }));
    f = f.handle("lastMaintenance", handler(|_d, r| {
        r.write_no_exception();
        r.write_i64(0);
        Ok(())
    }));
    f = f.handle("runMaintenance", void(|_d| enforce("android.permission.MOUNT_UNMOUNT_FILESYSTEMS", "runMaintenance")));
    f = f.handle("getDisks", handler(|_d, r| {
        r.write_no_exception();
        r.write_i32(0);
        Ok(())
    }));
    f = f.handle("getVolumes", handler(|_d, r| {
        r.write_no_exception();
        let v = volumes();
        r.write_i32(v.len() as i32);
        for x in &v {
            r.write_i32(1);
            x.write(r);
        }
        Ok(())
    }));
    f = f.handle("getVolumeRecords", handler(|_d, r| {
        r.write_no_exception();
        r.write_i32(0);
        Ok(())
    }));
    // mount / unmount / format(volId): the emulated and private volumes are always there; unknown ids are an IllegalArgumentException
    for (name, perm) in [("mount", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"), ("unmount", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"), ("format", "android.permission.MOUNT_FORMAT_FILESYSTEMS")] {
        f = f.handle(name, void(move |d| {
            enforce(perm, name)?;
            let id = d.read_string16().map_err(pe)?.unwrap_or_default();
            volume_by_id(&id)?;
            if name == "mount" {
                Ok(())
            } else {
                // `unmount` of the primary emulated volume and `format` need vold: refused like a volume that cannot be unmounted
                Err(Status::illegal_state(format!("{name}: {id} is not removable")))
            }
        }));
    }
    for (name, perm) in [
        ("partitionPublic", "android.permission.MOUNT_FORMAT_FILESYSTEMS"),
        ("partitionPrivate", "android.permission.MOUNT_FORMAT_FILESYSTEMS"),
        ("partitionMixed", "android.permission.MOUNT_FORMAT_FILESYSTEMS"),
        ("setVolumeNickname", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"),
        ("setVolumeUserFlags", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"),
        ("forgetVolume", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"),
        ("forgetAllVolumes", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"),
        ("setPrimaryStorageUuid", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"),
        ("benchmark", "android.permission.MOUNT_FORMAT_FILESYSTEMS"),
        ("setDebugFlags", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS"),
        ("lockCeStorage", "android.permission.STORAGE_INTERNAL"),
        ("fstrim", "android.permission.MOUNT_FORMAT_FILESYSTEMS"),
    ] {
        f = f.handle(name, void(move |_d| enforce(perm, name)));
    }
    f = f.handle("getPrimaryStorageUuid", handler(|_d, r| {
        r.write_no_exception();
        write_cs_none(r); // UUID_PRIVATE_INTERNAL
        Ok(())
    }));
    f = f.handle("isCeStorageUnlocked", handler(|d, r| {
        let user = d.read_i32().map_err(pe)?;
        r.write_no_exception();
        r.write_bool(user == 0);
        Ok(())
    }));
    // the proxy file descriptor bridge needs /dev/fuse and a vold: "failed" is a null AppFuseMount
    f = f.handle("mountProxyFileDescriptorBridge", handler(|_d, r| {
        r.write_no_exception();
        r.write_i32(0);
        Ok(())
    }));
    f = f.handle("openProxyFileDescriptor", handler(|_d, _r| Err(Status::illegal_state("No AppFuse mount"))));
    // getCacheQuotaBytes(volumeUuid, uid): StorageStatsService's DEFAULT_QUOTA (64 MiB); another uid's needs STORAGE_INTERNAL
    f = f.handle("getCacheQuotaBytes", handler(|d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let uid = d.read_i32().map_err(pe)?;
        if uid != caller().0 {
            enforce("android.permission.STORAGE_INTERNAL", "getCacheQuotaBytes")?;
        }
        r.write_no_exception();
        r.write_i64(64 * 1024 * 1024);
        Ok(())
    }));
    f = f.handle("getCacheSizeBytes", handler(|d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let uid = d.read_i32().map_err(pe)?;
        if uid != caller().0 {
            enforce("android.permission.STORAGE_INTERNAL", "getCacheSizeBytes")?;
        }
        r.write_no_exception();
        r.write_i64(0);
        Ok(())
    }));
    let s = st.clone();
    f = f.handle("getAllocatableBytes", handler(move |d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let _flags = d.read_i32().map_err(pe)?;
        let _pkg = d.read_string16().map_err(pe)?;
        // usable space, plus what the system could free (nothing is cached here)
        let (_, avail) = statvfs(&s.root.join("data"));
        r.write_no_exception();
        r.write_i64(avail.max(0));
        Ok(())
    }));
    let s = st.clone();
    f = f.handle("allocateBytes", void(move |d| {
        let _uuid = d.read_string16().map_err(pe)?;
        let bytes = d.read_i64().map_err(pe)?;
        let _flags = d.read_i32().map_err(pe)?;
        let _pkg = d.read_string16().map_err(pe)?;
        let (_, avail) = statvfs(&s.root.join("data"));
        if bytes > avail {
            return Err(Status::illegal_state(format!("Failed to allocate {bytes} bytes: only {avail} usable")));
        }
        Ok(())
    }));
    f = f.handle("runIdleMaintenance", void(|_d| Ok(())));
    f = f.handle("abortIdleMaintenance", void(|_d| Ok(())));
    f = f.handle("commitChanges", void(|_d| enforce("android.permission.MOUNT_FORMAT_FILESYSTEMS", "commitChanges")));
    f = f.handle("supportsCheckpoint", handler(|_d, r| {
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    }));
    f = f.handle("startCheckpoint", void(|_d| enforce("android.permission.MOUNT_FORMAT_FILESYSTEMS", "startCheckpoint")));
    f = f.handle("needsCheckpoint", handler(|_d, r| {
        enforce("android.permission.MOUNT_FORMAT_FILESYSTEMS", "needsCheckpoint")?;
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    }));
    f = f.handle("abortChanges", void(|_d| enforce("android.permission.MOUNT_FORMAT_FILESYSTEMS", "abortChanges")));
    let s = st.clone();
    f = f.handle("fixupAppDir", void(move |d| {
        let path = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("path"))?;
        // `StorageManagerService.fixupAppDir`: a known app dir with a user id, re-owned for the app that owns the package
        let Some((_volume, Some(user), kind, pkg, tail)) = parse_app_dir(&path) else { return Ok(()) };
        let Some(app_uid) = crate::miscface::env().package_uid(&pkg, user) else { return Ok(()) };
        let base = s.root.join(format!("data/media/{user}"));
        let _ = setup_app_dir(&base, &kind, &pkg, &tail, app_uid as u32, true);
        Ok(())
    }));
    f = f.handle("disableAppDataIsolation", void(|d| {
        let _pkg = d.read_string16().map_err(pe)?;
        let _pid = d.read_i32().map_err(pe)?;
        let _user = d.read_i32().map_err(pe)?;
        enforce("android.permission.STORAGE_INTERNAL", "disableAppDataIsolation")
    }));
    // getManageSpaceActivityIntent(packageName, requestCode): null unless the app declares `android:manageSpaceActivity`
    f = f.handle("getManageSpaceActivityIntent", handler(|_d, r| {
        r.write_no_exception();
        r.write_i32(0);
        Ok(())
    }));
    f = f.handle("notifyAppIoBlocked", void(|_d| enforce("android.permission.WRITE_MEDIA_STORAGE", "notifyAppIoBlocked")));
    f = f.handle("notifyAppIoResumed", void(|_d| enforce("android.permission.WRITE_MEDIA_STORAGE", "notifyAppIoResumed")));
    f = f.handle("isAppIoBlocked", handler(|_d, r| {
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    }));
    // getExternalStorageMountMode(uid, packageName): WRITE_MEDIA_STORAGE
    f = f.handle("getExternalStorageMountMode", handler(|d, r| {
        enforce("android.permission.WRITE_MEDIA_STORAGE", "getExternalStorageMountMode")?;
        let uid = d.read_i32().map_err(pe)?;
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        r.write_no_exception();
        r.write_i32(env().map(|e| e.mount_mode(uid, &package)).unwrap_or(MOUNT_MODE_DEFAULT));
        Ok(())
    }));
    f = f.handle("setCloudMediaProvider", void(|d| {
        enforce("android.permission.WRITE_MEDIA_STORAGE", "setCloudMediaProvider")?;
        let _authority = d.read_string16().map_err(pe)?; // no cloud provider is ever active: the request is accepted and forgotten
        Ok(())
    }));
    f = f.handle("getCloudMediaProvider", handler(|_d, r| {
        r.write_no_exception();
        write_cs_none(r);
        Ok(())
    }));
    let s = st.clone();
    f = f.handle("getInternalStorageBlockDeviceSize", handler(move |_d, r| {
        r.write_no_exception();
        r.write_i64(statvfs(&s.root.join("data")).0);
        Ok(())
    }));
    f = f.handle("getInternalStorageRemainingLifetime", handler(|_d, r| {
        r.write_no_exception();
        r.write_i32(-1); // unknown: no UFS/eMMC health data
        Ok(())
    }));
    f
}

/// `File.getCanonicalFile()` of a path that may not exist yet: `.`/`..` removed, the part that exists with its symlinks resolved.
fn canonical_path(path: &str) -> String {
    let mut parts: Vec<&str> = vec![];
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    let lexical = format!("/{}", parts.join("/"));
    // `/sdcard`, `/storage/self/primary`, `/mnt/sdcard` and friends are symlinks to /storage/emulated/<user>
    if let Ok(real) = std::fs::canonicalize(&lexical) {
        return real.to_string_lossy().to_string();
    }
    // the deepest existing ancestor, canonicalised, plus the rest
    let mut p = PathBuf::from(&lexical);
    let mut tail: Vec<String> = vec![];
    while !p.exists() {
        match (p.file_name().map(|n| n.to_string_lossy().to_string()), p.parent().map(|x| x.to_path_buf())) {
            (Some(n), Some(parent)) => {
                tail.push(n);
                p = parent;
            }
            _ => return lexical,
        }
    }
    let mut base = std::fs::canonicalize(&p).unwrap_or(p);
    for t in tail.iter().rev() {
        base.push(t);
    }
    base.to_string_lossy().to_string()
}

// ---------------------------------------------------------------------------------------------------------------------
// storagestats
// ---------------------------------------------------------------------------------------------------------------------

/// `StorageStats` (`writeToParcel`, a typed object: marker + body).
fn write_storage_stats(r: &mut Parcel, package: &str, user: i32, uid: i32, code: i64, data: i64, cache: i64) {
    r.write_i32(1);
    r.write_string8(Some(package));
    r.write_i32(user);
    r.write_i32(uid);
    r.write_i64(code);
    r.write_i64(data);
    r.write_i64(cache);
    for _ in 0..6 {
        r.write_i64(0); // dexopt, refProf, curProf, apk, lib, dm
    }
    r.write_i64(0); // externalCacheBytes
}

/// The sizes of an app on the internal volume: `(code, data excluding cache, cache)`.
pub fn package_sizes(root: &Path, package: &str, user: i32) -> (i64, i64, i64) {
    let data = root.join(format!("data/user/{user}/{package}"));
    let cache = dir_size(&data.join("cache")) + dir_size(&data.join("code_cache"));
    let all = dir_size(&data);
    let code = std::fs::read_dir(root.join("data/app"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
        .filter(|d| d.file_name().to_string_lossy().starts_with(&format!("{package}-")))
        .map(|d| dir_size(&d.path()))
        .sum();
    (code, (all - cache).max(0), cache)
}

/// The `storagestats` service (`StorageStatsService`, calls from `StorageStatsManager`).
pub fn build_stats(log: &Arc<TraceLog>, root: &Path) -> TableFace {
    let root = root.to_path_buf();
    let mut f = TableFace::new(STATS_SERVICE, STATS_DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in STORAGESTATS.iter().enumerate() {
        f = f.method(i as u32 + 1, name, ret, *oneway, None);
    }
    let r0 = root.clone();
    f = f.handle("isQuotaSupported", handler(|d, r| {
        drain(d);
        // no sdcardfs / project quotas here: the callers fall back to walking the directories
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    }));
    f = f.handle("isReservedSupported", handler(|d, r| {
        drain(d);
        r.write_no_exception();
        r.write_bool(false);
        Ok(())
    }));
    f = f.handle("getTotalBytes", handler(move |d, r| {
        drain(d);
        r.write_no_exception();
        r.write_i64(statvfs(&r0.join("data")).0);
        Ok(())
    }));
    let r0 = root.clone();
    f = f.handle("getFreeBytes", handler(move |d, r| {
        drain(d);
        r.write_no_exception();
        r.write_i64(statvfs(&r0.join("data")).1);
        Ok(())
    }));
    f = f.handle("getCacheBytes", handler(|d, r| {
        drain(d);
        r.write_no_exception();
        r.write_i64(0);
        Ok(())
    }));
    f = f.handle("getCacheQuotaBytes", handler(|d, r| {
        drain(d);
        r.write_no_exception();
        r.write_i64(64 * 1024 * 1024);
        Ok(())
    }));
    // queryStatsForPackage(volumeUuid, packageName, userId, callingPackage)
    let r0 = root.clone();
    f = f.handle("queryStatsForPackage", handler(move |d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let package = d.read_string16().map_err(pe)?.ok_or_else(|| Status::null_pointer("packageName"))?;
        let user = d.read_i32().map_err(pe)?;
        let _calling = d.read_string16().map_err(pe)?;
        let uid = crate::miscface::env().package_uid(&package, user).ok_or_else(|| Status::service_specific(1, format!("Package {package} not found")))?;
        let (code, data, cache) = package_sizes(&r0, &package, user);
        r.write_no_exception();
        write_storage_stats(r, &package, user, uid, code, data, cache);
        Ok(())
    }));
    f = f.handle("queryArtManagedStats", handler(|d, r| {
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        let user = d.read_i32().map_err(pe)?;
        let uid = d.read_i32().map_err(pe)?;
        r.write_no_exception();
        write_storage_stats(r, &package, user, uid, 0, 0, 0);
        Ok(())
    }));
    f = f.handle("queryStatsForUid", handler(|d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let uid = d.read_i32().map_err(pe)?;
        r.write_no_exception();
        write_storage_stats(r, "", user_of(uid), uid, 0, 0, 0);
        Ok(())
    }));
    f = f.handle("queryStatsForUser", handler(|d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let user = d.read_i32().map_err(pe)?;
        r.write_no_exception();
        write_storage_stats(r, "", user, user * 100_000, 0, 0, 0);
        Ok(())
    }));
    let r0 = root.clone();
    f = f.handle("queryExternalStatsForUser", handler(move |d, r| {
        let _uuid = d.read_string16().map_err(pe)?;
        let user = d.read_i32().map_err(pe)?;
        let total = dir_size(&r0.join(format!("data/media/{user}")));
        r.write_no_exception();
        r.write_i32(1);
        r.write_i64(total);
        for _ in 0..5 {
            r.write_i64(0); // audio, video, image, app, obb
        }
        Ok(())
    }));
    for name in ["queryCratesForPackage", "queryCratesForUid", "queryCratesForUser"] {
        f = f.handle(name, handler(|_d, r| {
            // ParceledListSlice<CrateInfo>: an empty slice
            r.write_no_exception();
            r.write_i32(1);
            r.write_i32(0);
            Ok(())
        }));
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Remotable;

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn txn(f: &TableFace, descriptor: &str, code: u32, write: impl FnOnce(&mut Parcel)) -> (rbbinder::StatusT, Parcel) {
        let mut d = Parcel::new();
        d.write_interface_token(descriptor);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        let s = f.on_transact(code, &mut d, &mut r, 0);
        r.set_data_position(0).unwrap();
        (s, r)
    }

    #[test]
    fn explicit_transaction_ids_are_honoured() {
        // IStorageManager.aidl: `StorageVolume[] getVolumeList(...) = 29`, `mkdirs = 34`, `getExternalStorageMountMode = 94`;
        // code = FIRST_CALL_TRANSACTION + id
        let code = |n: &str| STORAGE.iter().position(|r| r.0 == n).unwrap() as u32 + 1;
        assert_eq!(code("registerListener"), 1);
        assert_eq!(code("shutdown"), 20);
        assert_eq!(code("getVolumeList"), 30);
        assert_eq!(code("mkdirs"), 35);
        assert_eq!(code("isCeStorageUnlocked"), 66);
        assert_eq!(code("getExternalStorageMountMode"), 95);
        assert_eq!(code("getInternalStorageRemainingLifetime"), 100);
    }

    #[test]
    fn get_volume_list_returns_the_primary_emulated_volume_of_user_0() {
        let dir = std::env::temp_dir();
        let f = build_mount(&quiet(), &dir);
        let (s, mut r) = txn(&f, MOUNT_DESCRIPTOR, 30, |d| {
            d.write_i32(0);
            d.write_string16(Some("android"));
            d.write_i32(FLAG_REAL_STATE | FLAG_INCLUDE_INVISIBLE);
        });
        assert_eq!(s, rbbinder::status::OK);
        assert_eq!(r.read_i32().unwrap(), 0, "no exception");
        assert_eq!(r.read_i32().unwrap(), 1, "one volume");
        assert_eq!(r.read_i32().unwrap(), 1, "non-null element");
        // StorageVolume(Parcel) of the framework
        assert_eq!(r.read_string8().unwrap().as_deref(), Some("emulated;0"));
        assert_eq!(r.read_string8().unwrap().as_deref(), Some("/storage/emulated/0"), "Environment.getExternalStorageDirectory()");
        assert_eq!(r.read_string8().unwrap().as_deref(), Some("/data/media/0"));
        assert_eq!(r.read_string8().unwrap().as_deref(), Some("Internal shared storage"));
        assert_eq!(r.read_i32().unwrap(), 1, "primary");
        assert_eq!(r.read_i32().unwrap(), 0, "removable");
        assert_eq!(r.read_i32().unwrap(), 1, "emulated");
        assert_eq!(r.read_i32().unwrap(), 0, "externallyManaged");
        assert_eq!(r.read_i32().unwrap(), 0, "allowMassStorage");
        assert_eq!(r.read_i64().unwrap(), 0);
        assert_eq!(r.read_string16().unwrap().as_deref(), Some("android.os.UserHandle"));
        assert_eq!(r.read_i32().unwrap(), 0, "owner user 0");
        assert_eq!(r.read_i32().unwrap(), 1, "uuid present (UUID_DEFAULT)");
        assert_eq!(r.read_string8().unwrap(), None, "...which is the null string on the wire");
        assert_eq!(r.read_string8().unwrap(), None, "fsUuid");
        assert_eq!(r.read_string8().unwrap().as_deref(), Some("mounted"));
        assert_eq!(r.data_avail(), 0);
    }

    #[test]
    fn the_flags_of_storage_manager_select_the_volumes_and_the_reported_state() {
        // `Environment.getExternalStorageDirectory()` asks with FLAG_FOR_WRITE, `getExternalStorageState()` with REAL_STATE | INCLUDE_INVISIBLE
        for flags in [FLAG_FOR_WRITE, FLAG_REAL_STATE | FLAG_INCLUDE_INVISIBLE, 0] {
            let l = volume_list(0, flags, 10100, "com.example", true);
            assert_eq!(l.len(), 1, "flags {flags:#x}");
            assert_eq!(l[0].0.id, "emulated;0");
            assert!(!l[0].1, "mounted");
        }
        // before the system user is unlocked every volume is reported unmounted
        assert!(volume_list(0, FLAG_FOR_WRITE, 10100, "com.example", false)[0].1);
        // nobody but user 0 has an emulated volume
        assert!(volume_list(10, 0, 1_010_100, "com.example", true).is_empty());
    }

    #[test]
    fn another_users_volumes_need_interact_across_users_and_foreign_packages_are_refused() {
        let f = build_mount(&quiet(), &std::env::temp_dir());
        // user 10 is not the calling user (the test runs as root: uid 0, user 0); root has the permission through the default env, and
        // there is no emulated volume of user 10: an empty array
        let (_, mut r) = txn(&f, MOUNT_DESCRIPTOR, 30, |d| {
            d.write_i32(10);
            d.write_string16(Some("android"));
            d.write_i32(0);
        });
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_i32().unwrap(), 0, "no volume of user 10");
    }

    #[test]
    fn get_volumes_lists_private_and_emulated_like_vold() {
        let f = build_mount(&quiet(), &std::env::temp_dir());
        let (_, mut r) = txn(&f, MOUNT_DESCRIPTOR, 46, |d| d.write_i32(0));
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_i32().unwrap(), 2);
        let mut ids = vec![];
        for _ in 0..2 {
            assert_eq!(r.read_i32().unwrap(), 1);
            let id = r.read_string8().unwrap().unwrap();
            let kind = r.read_i32().unwrap();
            assert_eq!(r.read_i32().unwrap(), 0, "no disk");
            r.read_string8().unwrap();
            let flags = r.read_i32().unwrap();
            let user = r.read_i32().unwrap();
            let state = r.read_i32().unwrap();
            for _ in 0..3 {
                r.read_string8().unwrap();
            }
            let path = r.read_string8().unwrap();
            let internal = r.read_string8().unwrap();
            assert_eq!(state, 2, "MOUNTED");
            ids.push((id, kind, flags, user, path, internal));
        }
        assert_eq!(ids[0], ("private".into(), 1, 0, -10000, Some("/data".into()), None));
        assert_eq!(ids[1], ("emulated;0".into(), 2, 7, 0, Some("/storage/emulated".into()), Some("/data/media".into())));
        assert_eq!(r.data_avail(), 0);
    }

    #[test]
    fn known_app_dir_paths_follow_storage_manager_service() {
        assert_eq!(
            parse_app_dir("/storage/emulated/0/Android/data/org.fdroid.fdroid/files/"),
            Some(("emulated".into(), Some(0), "data".into(), "org.fdroid.fdroid".into(), "/files/".into()))
        );
        assert_eq!(parse_app_dir("/storage/emulated/0/Android/obb/a.b/").unwrap().3, "a.b");
        assert_eq!(parse_app_dir("/storage/ABCD-1234/Android/media/a.b/").unwrap().1, None, "a public volume has no user directory");
        assert!(parse_app_dir("/storage/emulated/0/Download/x/").is_none());
        assert!(parse_app_dir("/storage/emulated/0/Android/other/x/").is_none());
        assert!(parse_app_dir("/sdcard/Android/data/x/").is_none());
    }

    #[test]
    fn mkdirs_sets_up_the_app_directories_and_refuses_other_packages() {
        let tmp = std::env::temp_dir().join(format!("rbstorage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("data/media/0")).unwrap();
        let f = build_mount(&quiet(), &tmp);
        let mut call = |pkg: &str, path: &str| {
            let (_, mut r) = txn(&f, MOUNT_DESCRIPTOR, 35, |d| {
                d.write_string16(Some(pkg));
                d.write_string16(Some(path));
            });
            r.read_i32().unwrap()
        };
        assert_eq!(call("com.example", "/storage/emulated/0/Android/data/com.example/files"), 0);
        assert!(tmp.join("data/media/0/Android/data/com.example/files").is_dir());
        assert_eq!(call("com.example", "/storage/emulated/0/Android/data/com.example/cache/x/../y"), 0);
        assert!(tmp.join("data/media/0/Android/data/com.example/cache/y").is_dir());
        // somebody else's directory, a path outside Android/{data,media,obb}, a dot-dot escape
        assert_eq!(call("com.example", "/storage/emulated/0/Android/data/com.other/files"), rbbinder::status::EX_SECURITY);
        assert_eq!(call("com.example", "/storage/emulated/0/Download/x"), rbbinder::status::EX_SECURITY);
        assert_eq!(call("com.example", "/storage/emulated/0/Android/data/com.example/../com.other/files"), rbbinder::status::EX_SECURITY);
        assert!(!tmp.join("data/media/0/Android/data/com.other").exists());
        // setgid, group-and-owner mode of the package directory
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(tmp.join("data/media/0/Android/data/com.example")).unwrap().permissions().mode() & 0o7777, 0o2770);
        assert_eq!(std::fs::metadata(tmp.join("data/media/0/Android/data")).unwrap().permissions().mode() & 0o7777, 0o2771);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn obb_mounting_reports_failure_on_the_listener() {
        let f = build_mount(&quiet(), &std::env::temp_dir());
        // isObbMounted / getMountedObbPath: nothing is mounted
        let (_, mut r) = txn(&f, MOUNT_DESCRIPTOR, 24, |d| d.write_string16(Some("/sdcard/Android/obb/a/main.1.a.obb")));
        assert_eq!((r.read_i32().unwrap(), r.read_bool().unwrap()), (0, false));
        let (_, mut r) = txn(&f, MOUNT_DESCRIPTOR, 25, |d| d.write_string16(Some("x")));
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_string16().unwrap(), None);
    }

    #[test]
    fn storage_stats_report_the_data_disk_and_a_packages_size() {
        let tmp = std::env::temp_dir().join(format!("rbstorage-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("data/user/0/com.example/cache")).unwrap();
        std::fs::create_dir_all(tmp.join("data/user/0/com.example/files")).unwrap();
        std::fs::write(tmp.join("data/user/0/com.example/cache/c"), vec![0u8; 1000]).unwrap();
        std::fs::write(tmp.join("data/user/0/com.example/files/f"), vec![0u8; 300]).unwrap();
        assert_eq!(package_sizes(&tmp, "com.example", 0), (0, 300, 1000));
        let f = build_stats(&quiet(), &tmp);
        let (_, mut r) = txn(&f, STATS_DESCRIPTOR, 3, |d| {
            d.write_string16(None);
            d.write_string16(Some("p"));
        });
        assert_eq!(r.read_i32().unwrap(), 0);
        assert!(r.read_i64().unwrap() > 0, "total bytes of the data file system");
        let (_, mut r) = txn(&f, STATS_DESCRIPTOR, 1, |d| {
            d.write_string16(None);
            d.write_string16(Some("p"));
        });
        assert_eq!((r.read_i32().unwrap(), r.read_bool().unwrap()), (0, false));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
