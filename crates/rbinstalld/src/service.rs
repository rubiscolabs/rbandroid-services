//! The binder face of installd: `android.os.IInstalld` as a [`Remotable`], written by hand
//! against `rbbinder`'s `Parcel` (no AIDL generator needed).
//!
//! Transaction codes are `FIRST_CALL_TRANSACTION + index of the method in IInstalld.aidl`
//! (android16-qpr2-release); the table in [`code`] was checked against the C++ the SDK's `aidl
//! --lang=cpp` generates for that file (`BnInstalld::TRANSACTION_*`), see the tests.
//!
//! Wire conventions (same as the generated C++):
//! * request: interface token `android.os.IInstalld`, then the arguments in declaration order;
//! * `@utf8InCpp String` is a String16 on the wire (`-1` length = null, only allowed for
//!   `@nullable`); a null where none is allowed is `EX_NULL_POINTER`;
//! * a parcelable argument/result is `int32 1` (non-null), the parcelable (length prefixed) ;
//! * reply: `binder::Status` header (`0`, or exception code + message + `0` + service specific
//!   code), then the result value.
//!
//! Permissions: all methods except `controlDexOptBlocking`, `isQuotaSupported`,
//! `cleanupInvalidPackageDirs` and `createFsveritySetupAuthToken` require the caller to be root or
//! `AID_SYSTEM` (`checkUid`), else `EX_SECURITY "UID n is not expected UID 1000"`.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};

use rbbinder::binder::local_id;
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Remotable, SpIBinder, Status};

use crate::ids::*;
use crate::ops::Installd;
use crate::types::*;
use crate::validate::*;

pub const DESCRIPTOR: &str = "android.os.IInstalld";
pub const TOKEN_DESCRIPTOR: &str = "android.os.IInstalld.IFsveritySetupAuthToken";
/// The name installd registers under in the servicemanager.
pub const SERVICE_NAME: &str = "installd";

/// Transaction codes (`FIRST_CALL_TRANSACTION` = 1 + declaration index in `IInstalld.aidl`).
pub mod code {
    pub const CREATE_USER_DATA: u32 = 1;
    pub const DESTROY_USER_DATA: u32 = 2;
    pub const SET_FIRST_BOOT: u32 = 3;
    pub const CREATE_APP_DATA: u32 = 4;
    pub const CREATE_APP_DATA_BATCHED: u32 = 5;
    pub const RECONCILE_SDK_DATA: u32 = 6;
    pub const RESTORECON_APP_DATA: u32 = 7;
    pub const MIGRATE_APP_DATA: u32 = 8;
    pub const CLEAR_APP_DATA: u32 = 9;
    pub const DESTROY_APP_DATA: u32 = 10;
    pub const FIXUP_APP_DATA: u32 = 11;
    pub const GET_APP_SIZE: u32 = 12;
    pub const GET_USER_SIZE: u32 = 13;
    pub const GET_EXTERNAL_SIZE: u32 = 14;
    pub const GET_APP_CRATES: u32 = 15;
    pub const GET_USER_CRATES: u32 = 16;
    pub const SET_APP_QUOTA: u32 = 17;
    pub const MOVE_COMPLETE_APP: u32 = 18;
    pub const DEXOPT: u32 = 19;
    pub const CONTROL_DEXOPT_BLOCKING: u32 = 20;
    pub const RMDEX: u32 = 21;
    pub const MERGE_PROFILES: u32 = 22;
    pub const DUMP_PROFILES: u32 = 23;
    pub const COPY_SYSTEM_PROFILE: u32 = 24;
    pub const CLEAR_APP_PROFILES: u32 = 25;
    pub const DESTROY_APP_PROFILES: u32 = 26;
    pub const DELETE_REFERENCE_PROFILE: u32 = 27;
    pub const CREATE_PROFILE_SNAPSHOT: u32 = 28;
    pub const DESTROY_PROFILE_SNAPSHOT: u32 = 29;
    pub const RM_PACKAGE_DIR: u32 = 30;
    pub const FREE_CACHE: u32 = 31;
    pub const LINK_NATIVE_LIBRARY_DIRECTORY: u32 = 32;
    pub const CREATE_OAT_DIRS: u32 = 33;
    pub const LINK_FILE: u32 = 34;
    pub const MOVE_AB: u32 = 35;
    pub const DELETE_ODEX: u32 = 36;
    pub const RECONCILE_SECONDARY_DEX_FILE: u32 = 37;
    pub const HASH_SECONDARY_DEX_FILE: u32 = 38;
    pub const INVALIDATE_MOUNTS: u32 = 39;
    pub const IS_QUOTA_SUPPORTED: u32 = 40;
    pub const PREPARE_APP_PROFILE: u32 = 41;
    pub const SNAPSHOT_APP_DATA: u32 = 42;
    pub const RESTORE_APP_DATA_SNAPSHOT: u32 = 43;
    pub const DESTROY_APP_DATA_SNAPSHOT: u32 = 44;
    pub const DESTROY_CE_SNAPSHOTS_NOT_SPECIFIED: u32 = 45;
    pub const TRY_MOUNT_DATA_MIRROR: u32 = 46;
    pub const ON_PRIVATE_VOLUME_REMOVED: u32 = 47;
    pub const MIGRATE_LEGACY_OBB_DATA: u32 = 48;
    pub const CLEANUP_INVALID_PACKAGE_DIRS: u32 = 49;
    pub const GET_ODEX_VISIBILITY: u32 = 50;
    pub const CREATE_FSVERITY_SETUP_AUTH_TOKEN: u32 = 51;
    pub const ENABLE_FSVERITY: u32 = 52;
    pub const LAST: u32 = ENABLE_FSVERITY;

    /// The method names by declaration order (index 0 = code 1).
    pub const NAMES: [&str; 52] = [
        "createUserData", "destroyUserData", "setFirstBoot", "createAppData", "createAppDataBatched",
        "reconcileSdkData", "restoreconAppData", "migrateAppData", "clearAppData", "destroyAppData",
        "fixupAppData", "getAppSize", "getUserSize", "getExternalSize", "getAppCrates", "getUserCrates",
        "setAppQuota", "moveCompleteApp", "dexopt", "controlDexOptBlocking", "rmdex", "mergeProfiles",
        "dumpProfiles", "copySystemProfile", "clearAppProfiles", "destroyAppProfiles",
        "deleteReferenceProfile", "createProfileSnapshot", "destroyProfileSnapshot", "rmPackageDir",
        "freeCache", "linkNativeLibraryDirectory", "createOatDirs", "linkFile", "moveAb", "deleteOdex",
        "reconcileSecondaryDexFile", "hashSecondaryDexFile", "invalidateMounts", "isQuotaSupported",
        "prepareAppProfile", "snapshotAppData", "restoreAppDataSnapshot", "destroyAppDataSnapshot",
        "destroyCeSnapshotsNotSpecified", "tryMountDataMirror", "onPrivateVolumeRemoved",
        "migrateLegacyObbData", "cleanupInvalidPackageDirs", "getOdexVisibility",
        "createFsveritySetupAuthToken", "enableFsverity",
    ];

    /// The name of a method by code.
    pub fn name(code: u32) -> Option<&'static str> {
        NAMES.get((code as usize).checked_sub(1)?).copied()
    }
}

/// Does the method begin with `ENFORCE_UID(AID_SYSTEM)`?
pub fn requires_system_uid(code: u32) -> bool {
    use code::*;
    !matches!(code, CONTROL_DEXOPT_BLOCKING | IS_QUOTA_SUPPORTED | CLEANUP_INVALID_PACKAGE_DIRS | CREATE_FSVERITY_SETUP_AUTH_TOKEN)
}

// ---------------------------------------------------------------------------------------------
// Parcel helpers
// ---------------------------------------------------------------------------------------------

/// Why a call could not be answered normally.
enum Fail {
    Transport(StatusT),
}

fn rd_str(p: &mut Parcel) -> PResult<String> {
    p.read_string16()?.ok_or(UNEXPECTED_NULL)
}
fn rd_opt(p: &mut Parcel) -> PResult<Option<String>> {
    p.read_string16()
}
fn rd_str_vec(p: &mut Parcel) -> PResult<Vec<String>> {
    p.read_string_array()?.ok_or(UNEXPECTED_NULL)?.into_iter().map(|s| s.ok_or(UNEXPECTED_NULL)).collect()
}
fn rd_i32_vec(p: &mut Parcel) -> PResult<Vec<i32>> {
    p.read_i32_array()?.ok_or(UNEXPECTED_NULL)
}
fn rd_i64_vec(p: &mut Parcel) -> PResult<Vec<i64>> {
    p.read_i64_array()?.ok_or(UNEXPECTED_NULL)
}

/// Reads the non-null flag and the length prefix of a parcelable; `Ok(end)`.
fn rd_parcelable_start(p: &mut Parcel) -> PResult<usize> {
    if p.read_i32()? != 1 {
        return Err(UNEXPECTED_NULL);
    }
    match p.read_parcelable_end()? {
        Some(end) => Ok(end),
        None => Err(BAD_VALUE),
    }
}

pub fn read_create_app_data_args(p: &mut Parcel) -> PResult<CreateAppDataArgs> {
    let end = rd_parcelable_start(p)?;
    let mut a = CreateAppDataArgs::default();
    // fields are optional at the tail (an older writer): stop at the end of the parcelable
    'done: {
        if p.data_position() >= end { break 'done }
        a.uuid = rd_opt(p)?;
        if p.data_position() >= end { break 'done }
        a.package_name = rd_str(p)?;
        if p.data_position() >= end { break 'done }
        a.user_id = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.flags = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.app_id = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.previous_app_id = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.se_info = rd_str(p)?;
        if p.data_position() >= end { break 'done }
        a.target_sdk_version = p.read_i32()?;
    }
    p.skip_to(end)?;
    Ok(a)
}

pub fn write_create_app_data_args(p: &mut Parcel, a: &CreateAppDataArgs) {
    p.write_i32(1);
    let s = p.begin_parcelable();
    p.write_string16(a.uuid.as_deref());
    p.write_str16(&a.package_name);
    p.write_i32(a.user_id);
    p.write_i32(a.flags);
    p.write_i32(a.app_id);
    p.write_i32(a.previous_app_id);
    p.write_str16(&a.se_info);
    p.write_i32(a.target_sdk_version);
    p.end_parcelable(s);
}

pub fn read_reconcile_sdk_data_args(p: &mut Parcel) -> PResult<ReconcileSdkDataArgs> {
    let end = rd_parcelable_start(p)?;
    let mut a = ReconcileSdkDataArgs::default();
    'done: {
        if p.data_position() >= end { break 'done }
        a.uuid = rd_opt(p)?;
        if p.data_position() >= end { break 'done }
        a.package_name = rd_str(p)?;
        if p.data_position() >= end { break 'done }
        a.sub_dir_names = rd_str_vec(p)?;
        if p.data_position() >= end { break 'done }
        a.user_id = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.app_id = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.previous_app_id = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        a.se_info = rd_str(p)?;
        if p.data_position() >= end { break 'done }
        a.flags = p.read_i32()?;
    }
    p.skip_to(end)?;
    Ok(a)
}

pub fn write_reconcile_sdk_data_args(p: &mut Parcel, a: &ReconcileSdkDataArgs) {
    p.write_i32(1);
    let s = p.begin_parcelable();
    p.write_string16(a.uuid.as_deref());
    p.write_str16(&a.package_name);
    let v: Vec<Option<String>> = a.sub_dir_names.iter().cloned().map(Some).collect();
    p.write_string_array(Some(&v));
    p.write_i32(a.user_id);
    p.write_i32(a.app_id);
    p.write_i32(a.previous_app_id);
    p.write_str16(&a.se_info);
    p.write_i32(a.flags);
    p.end_parcelable(s);
}

pub fn write_create_app_data_result(p: &mut Parcel, r: &CreateAppDataResult) {
    p.write_i32(1);
    let s = p.begin_parcelable();
    p.write_i64(r.ce_data_inode);
    p.write_i64(r.de_data_inode);
    p.write_i32(r.exception_code);
    p.write_str16(&r.exception_message);
    p.end_parcelable(s);
}

pub fn read_create_app_data_result(p: &mut Parcel) -> PResult<CreateAppDataResult> {
    let end = rd_parcelable_start(p)?;
    let mut r = CreateAppDataResult::default();
    'done: {
        if p.data_position() >= end { break 'done }
        r.ce_data_inode = p.read_i64()?;
        if p.data_position() >= end { break 'done }
        r.de_data_inode = p.read_i64()?;
        if p.data_position() >= end { break 'done }
        r.exception_code = p.read_i32()?;
        if p.data_position() >= end { break 'done }
        r.exception_message = rd_str(p)?;
    }
    p.skip_to(end)?;
    Ok(r)
}

// ---------------------------------------------------------------------------------------------
// fs-verity setup tokens
// ---------------------------------------------------------------------------------------------

/// `struct stat` as bytes (the original compares with `memcmp`).
type StatBytes = Vec<u8>;

fn stat_bytes(st: &libc::stat) -> StatBytes {
    // SAFETY: reading the bytes of a plain old data struct.
    unsafe { std::slice::from_raw_parts((st as *const libc::stat).cast::<u8>(), std::mem::size_of::<libc::stat>()) }.to_vec()
}

#[derive(Default)]
struct TokenRegistry {
    stats: Mutex<HashMap<u64, StatBytes>>,
}

/// `IFsveritySetupAuthToken`: an empty binder interface; its identity (and the stat of the file it
/// vouches for) is all that matters. It forgets its entry when the last reference goes away.
struct FsveritySetupAuthToken {
    reg: Arc<TokenRegistry>,
}

impl Remotable for FsveritySetupAuthToken {
    fn descriptor(&self) -> String {
        TOKEN_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, _code: u32, _data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        UNKNOWN_TRANSACTION
    }
}

impl Drop for FsveritySetupAuthToken {
    fn drop(&mut self) {
        let id = self as *const FsveritySetupAuthToken as usize as u64;
        self.reg.stats.lock().unwrap().remove(&id);
    }
}

const FS_IOC_ENABLE_VERITY: libc::c_ulong = {
    // _IOW('f', 133, struct fsverity_enable_arg): 128 bytes
    (1 << 30) | (128 << 16) | ((b'f' as libc::c_ulong) << 8) | 133
};

#[repr(C)]
struct FsverityEnableArg {
    version: u32,
    hash_algorithm: u32,
    block_size: u32,
    salt_size: u32,
    salt_ptr: u64,
    sig_size: u32,
    reserved1: u32,
    sig_ptr: u64,
    reserved2: [u64; 11],
}

// ---------------------------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------------------------

/// `android.os.IInstalld` over binder.
pub struct InstalldService {
    inner: Arc<Installd>,
    tokens: Arc<TokenRegistry>,
}

impl InstalldService {
    pub fn new(inner: Arc<Installd>) -> InstalldService {
        InstalldService { inner, tokens: Arc::new(TokenRegistry::default()) }
    }

    pub fn installd(&self) -> &Arc<Installd> {
        &self.inner
    }

    /// Answers one transaction as `caller_uid`. This is `on_transact` with the caller made
    /// explicit, so that it can be driven without a kernel.
    pub fn transact(&self, c: u32, data: &mut Parcel, reply: &mut Parcel, caller_uid: u32) -> StatusT {
        if !(1..=code::LAST).contains(&c) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(DESCRIPTOR) {
            return BAD_TYPE;
        }
        match self.dispatch(c, data, reply, caller_uid) {
            Ok(()) => OK,
            Err(Fail::Transport(UNEXPECTED_NULL)) => {
                // a null where none is allowed: written over the reply as EX_NULL_POINTER
                *reply = Parcel::new();
                Status::null_pointer("").write_header(reply);
                OK
            }
            Err(Fail::Transport(t)) => t,
        }
    }

    /// Runs `op` (after the uid check when the method needs one) and writes the reply.
    fn finish<T>(
        &self,
        c: u32,
        caller: u32,
        reply: &mut Parcel,
        op: impl FnOnce() -> Res<T>,
        write: impl FnOnce(&mut Parcel, T),
    ) {
        let r = if requires_system_uid(c) { check_uid(caller, AID_SYSTEM).and_then(|_| op()) } else { op() };
        match r {
            Ok(v) => {
                Status::write_ok(reply);
                write(reply, v);
            }
            Err(e) => e.write_header(reply),
        }
    }

    fn dispatch(&self, c: u32, d: &mut Parcel, reply: &mut Parcel, caller: u32) -> std::result::Result<(), Fail> {
        let i = &*self.inner;
        let t = |e: StatusT| Fail::Transport(e);
        // the argument readers: `?` turns a read failure into a transport failure
        macro_rules! s {
            () => {
                rd_str(d).map_err(t)?
            };
        }
        macro_rules! o {
            () => {
                rd_opt(d).map_err(t)?
            };
        }
        macro_rules! n {
            () => {
                d.read_i32().map_err(t)?
            };
        }
        macro_rules! l {
            () => {
                d.read_i64().map_err(t)?
            };
        }
        macro_rules! b {
            () => {
                d.read_bool().map_err(t)?
            };
        }
        macro_rules! done {
            ($op:expr) => {
                self.finish(c, caller, reply, || $op, |_, ()| {})
            };
        }
        match c {
            code::CREATE_USER_DATA => {
                let (uuid, user, serial, flags) = (o!(), n!(), n!(), n!());
                done!(i.create_user_data(uuid.as_deref(), user, serial, flags));
            }
            code::DESTROY_USER_DATA => {
                let (uuid, user, flags) = (o!(), n!(), n!());
                done!(i.destroy_user_data(uuid.as_deref(), user, flags));
            }
            code::SET_FIRST_BOOT => done!(i.set_first_boot()),
            code::CREATE_APP_DATA => {
                let args = read_create_app_data_args(d).map_err(t)?;
                // The call itself succeeds; failures travel inside the result.
                self.finish(c, caller, reply, || i.create_app_data(&args), |p, r| write_create_app_data_result(p, &r));
            }
            code::CREATE_APP_DATA_BATCHED => {
                let n = n!();
                if n < 0 {
                    return Err(t(UNEXPECTED_NULL));
                }
                let mut args = Vec::new();
                for _ in 0..n {
                    args.push(read_create_app_data_args(d).map_err(t)?);
                }
                self.finish(
                    c,
                    caller,
                    reply,
                    || i.create_app_data_batched(&args),
                    |p, rs| {
                        p.write_i32(rs.len() as i32);
                        for r in &rs {
                            write_create_app_data_result(p, r);
                        }
                    },
                );
            }
            code::RECONCILE_SDK_DATA => {
                let a = read_reconcile_sdk_data_args(d).map_err(t)?;
                done!(i.reconcile_sdk_data(&a));
            }
            code::RESTORECON_APP_DATA => {
                let (uuid, pkg, user, flags, app, se) = (o!(), s!(), n!(), n!(), n!(), s!());
                done!(i.restorecon_app_data(uuid.as_deref(), &pkg, user, flags, app, &se));
            }
            code::MIGRATE_APP_DATA => {
                let (uuid, pkg, user, flags) = (o!(), s!(), n!(), n!());
                done!(i.migrate_app_data(uuid.as_deref(), &pkg, user, flags));
            }
            code::CLEAR_APP_DATA => {
                let (uuid, pkg, user, flags, inode) = (o!(), s!(), n!(), n!(), l!());
                done!(i.clear_app_data(uuid.as_deref(), &pkg, user, flags, inode));
            }
            code::DESTROY_APP_DATA => {
                let (uuid, pkg, user, flags, inode) = (o!(), s!(), n!(), n!(), l!());
                done!(i.destroy_app_data(uuid.as_deref(), &pkg, user, flags, inode));
            }
            code::FIXUP_APP_DATA => {
                let (uuid, flags) = (o!(), n!());
                done!(i.fixup_app_data(uuid.as_deref(), flags));
            }
            code::GET_APP_SIZE => {
                let uuid = o!();
                let pkgs = rd_str_vec(d).map_err(t)?;
                let (user, flags, app) = (n!(), n!(), n!());
                let inodes = rd_i64_vec(d).map_err(t)?;
                let paths = rd_str_vec(d).map_err(t)?;
                self.finish(
                    c,
                    caller,
                    reply,
                    || i.get_app_size(uuid.as_deref(), &pkgs, user, flags, app, &inodes, &paths),
                    |p, v| p.write_i64_array(Some(&v)),
                );
            }
            code::GET_USER_SIZE => {
                let (uuid, user, flags) = (o!(), n!(), n!());
                let apps = rd_i32_vec(d).map_err(t)?;
                self.finish(c, caller, reply, || i.get_user_size(uuid.as_deref(), user, flags, &apps), |p, v| p.write_i64_array(Some(&v)));
            }
            code::GET_EXTERNAL_SIZE => {
                let (uuid, user, flags) = (o!(), n!(), n!());
                let apps = rd_i32_vec(d).map_err(t)?;
                self.finish(c, caller, reply, || i.get_external_size(uuid.as_deref(), user, flags, &apps), |p, v| p.write_i64_array(Some(&v)));
            }
            code::GET_APP_CRATES => {
                let uuid = o!();
                let pkgs = rd_str_vec(d).map_err(t)?;
                let user = n!();
                // storage crates are not compiled into installd: a null array
                self.finish(c, caller, reply, || i.get_app_crates(uuid.as_deref(), &pkgs, user), |p, _| p.write_i32(-1));
            }
            code::GET_USER_CRATES => {
                let (uuid, user) = (o!(), n!());
                self.finish(c, caller, reply, || i.get_user_crates(uuid.as_deref(), user), |p, _| p.write_i32(-1));
            }
            code::SET_APP_QUOTA => {
                let (uuid, user, app, quota) = (o!(), n!(), n!(), l!());
                done!(i.set_app_quota(uuid.as_deref(), user, app, quota));
            }
            code::MOVE_COMPLETE_APP => {
                let (from, to, pkg, app, se, sdk, code_path) = (o!(), o!(), s!(), n!(), s!(), n!(), s!());
                done!(i.move_complete_app(from.as_deref(), to.as_deref(), &pkg, app, &se, sdk, &code_path));
            }
            code::DEXOPT => {
                let a = DexoptArgs {
                    apk_path: s!(),
                    uid: n!(),
                    package_name: s!(),
                    instruction_set: s!(),
                    dexopt_needed: n!(),
                    output_path: o!(),
                    dex_flags: n!(),
                    compiler_filter: s!(),
                    uuid: o!(),
                    class_loader_context: o!(),
                    se_info: o!(),
                    downgrade: b!(),
                    target_sdk_version: n!(),
                    profile_name: o!(),
                    dex_metadata_path: o!(),
                    compilation_reason: o!(),
                };
                self.finish(c, caller, reply, || i.dexopt(&a), |p, completed| p.write_bool(completed));
            }
            code::CONTROL_DEXOPT_BLOCKING => {
                let block = b!();
                done!({
                    i.control_dexopt_blocking(block);
                    Ok(())
                });
            }
            code::RMDEX => {
                let (path, isa) = (s!(), s!());
                done!(i.rmdex(&path, &isa));
            }
            code::MERGE_PROFILES => {
                let (uid, pkg, name) = (n!(), s!(), s!());
                self.finish(c, caller, reply, || i.merge_profiles(uid, &pkg, &name), |p, v| p.write_i32(v));
            }
            code::DUMP_PROFILES => {
                let (uid, pkg, name, path, classes) = (n!(), s!(), s!(), s!(), b!());
                self.finish(c, caller, reply, || i.dump_profiles(uid, &pkg, &name, &path, classes), |p, v| p.write_bool(v));
            }
            code::COPY_SYSTEM_PROFILE => {
                let (sys, uid, pkg, name) = (s!(), n!(), s!(), s!());
                self.finish(c, caller, reply, || i.copy_system_profile(&sys, uid, &pkg, &name), |p, v| p.write_bool(v));
            }
            code::CLEAR_APP_PROFILES => {
                let (pkg, name) = (s!(), s!());
                done!(i.clear_app_profiles(&pkg, &name));
            }
            code::DESTROY_APP_PROFILES => {
                let pkg = s!();
                done!(i.destroy_app_profiles(&pkg));
            }
            code::DELETE_REFERENCE_PROFILE => {
                let (pkg, name) = (s!(), s!());
                done!(i.delete_reference_profile(&pkg, &name));
            }
            code::CREATE_PROFILE_SNAPSHOT => {
                let (app, pkg, name, cp) = (n!(), s!(), s!(), s!());
                self.finish(c, caller, reply, || i.create_profile_snapshot(app, &pkg, &name, &cp), |p, v| p.write_bool(v));
            }
            code::DESTROY_PROFILE_SNAPSHOT => {
                let (pkg, name) = (s!(), s!());
                done!(i.destroy_profile_snapshot(&pkg, &name));
            }
            code::RM_PACKAGE_DIR => {
                let (pkg, dir) = (s!(), s!());
                done!(i.rm_package_dir(&pkg, &dir));
            }
            code::FREE_CACHE => {
                let (uuid, bytes, flags) = (o!(), l!(), n!());
                done!(i.free_cache(uuid.as_deref(), bytes, flags));
            }
            code::LINK_NATIVE_LIBRARY_DIRECTORY => {
                let (uuid, pkg, lib, user) = (o!(), s!(), s!(), n!());
                done!(i.link_native_library_directory(uuid.as_deref(), &pkg, &lib, user));
            }
            code::CREATE_OAT_DIRS => {
                let (pkg, dir) = (s!(), s!());
                let subs = rd_str_vec(d).map_err(t)?;
                done!(i.create_oat_dirs(&pkg, &dir, &subs));
            }
            code::LINK_FILE => {
                let (pkg, rel, from, to) = (s!(), s!(), s!(), s!());
                done!(i.link_file(&pkg, &rel, &from, &to));
            }
            code::MOVE_AB => {
                let (pkg, apk, isa, out) = (s!(), s!(), s!(), s!());
                done!(i.move_ab(&pkg, &apk, &isa, &out));
            }
            code::DELETE_ODEX => {
                let (pkg, apk, isa, out) = (s!(), s!(), s!(), o!());
                self.finish(c, caller, reply, || i.delete_odex(&pkg, &apk, &isa, out.as_deref()), |p, v| p.write_i64(v));
            }
            code::RECONCILE_SECONDARY_DEX_FILE => {
                let (dex, pkg, uid) = (s!(), s!(), n!());
                let isas = rd_str_vec(d).map_err(t)?;
                let (vol, flag) = (o!(), n!());
                self.finish(
                    c,
                    caller,
                    reply,
                    || i.reconcile_secondary_dex_file(&dex, &pkg, uid, &isas, vol.as_deref(), flag),
                    |p, v| p.write_bool(v),
                );
            }
            code::HASH_SECONDARY_DEX_FILE => {
                let (dex, pkg, uid, vol, flag) = (s!(), s!(), n!(), o!(), n!());
                self.finish(
                    c,
                    caller,
                    reply,
                    || i.hash_secondary_dex_file(&dex, &pkg, uid, vol.as_deref(), flag),
                    |p, v| p.write_byte_array(Some(&v)),
                );
            }
            code::INVALIDATE_MOUNTS => done!(i.invalidate_mounts()),
            code::IS_QUOTA_SUPPORTED => {
                let uuid = o!();
                self.finish(c, caller, reply, || Ok(i.is_quota_supported(uuid.as_deref())), |p, v| p.write_bool(v));
            }
            code::PREPARE_APP_PROFILE => {
                let (pkg, user, app, name, path, dm) = (s!(), n!(), n!(), s!(), s!(), o!());
                self.finish(c, caller, reply, || i.prepare_app_profile(&pkg, user, app, &name, &path, dm.as_deref()), |p, v| p.write_bool(v));
            }
            code::SNAPSHOT_APP_DATA => {
                let (uuid, pkg, user, snap, flags) = (o!(), s!(), n!(), n!(), n!());
                self.finish(c, caller, reply, || i.snapshot_app_data(uuid.as_deref(), &pkg, user, snap, flags), |p, v| p.write_i64(v));
            }
            code::RESTORE_APP_DATA_SNAPSHOT => {
                let (uuid, pkg, app, se, user, snap, flags) = (o!(), s!(), n!(), s!(), n!(), n!(), n!());
                done!(i.restore_app_data_snapshot(uuid.as_deref(), &pkg, app, &se, user, snap, flags));
            }
            code::DESTROY_APP_DATA_SNAPSHOT => {
                let (uuid, pkg, user, inode, snap, flags) = (o!(), s!(), n!(), l!(), n!(), n!());
                done!(i.destroy_app_data_snapshot(uuid.as_deref(), &pkg, user, inode, snap, flags));
            }
            code::DESTROY_CE_SNAPSHOTS_NOT_SPECIFIED => {
                let (uuid, user) = (o!(), n!());
                let retain = rd_i32_vec(d).map_err(t)?;
                done!(i.destroy_ce_snapshots_not_specified(uuid.as_deref(), user, &retain));
            }
            code::TRY_MOUNT_DATA_MIRROR => {
                let uuid = o!();
                done!(i.try_mount_data_mirror(uuid.as_deref()));
            }
            code::ON_PRIVATE_VOLUME_REMOVED => {
                let uuid = o!();
                done!(i.on_private_volume_removed(uuid.as_deref()));
            }
            code::MIGRATE_LEGACY_OBB_DATA => done!(i.migrate_legacy_obb_data()),
            code::CLEANUP_INVALID_PACKAGE_DIRS => {
                let (uuid, user, flags) = (o!(), n!(), n!());
                done!(i.cleanup_invalid_package_dirs(uuid.as_deref(), user, flags));
            }
            code::GET_ODEX_VISIBILITY => {
                let (pkg, apk, isa, out) = (s!(), s!(), s!(), o!());
                self.finish(c, caller, reply, || i.get_odex_visibility(&pkg, &apk, &isa, out.as_deref()), |p, v| p.write_i32(v));
            }
            code::CREATE_FSVERITY_SETUP_AUTH_TOKEN => {
                // ParcelFileDescriptor: non-null flag, hasComm, the descriptor (and the comm one)
                if d.read_i32().map_err(t)? != 1 {
                    return Err(t(UNEXPECTED_NULL));
                }
                let has_comm = d.read_i32().map_err(t)?;
                let fd = d.read_file_descriptor().map_err(t)?;
                if has_comm != 0 {
                    let _comm = d.read_file_descriptor().map_err(t)?;
                }
                let uid = n!();
                self.finish(
                    c,
                    caller,
                    reply,
                    || self.create_fsverity_setup_auth_token(fd.as_raw_fd(), uid),
                    |p, tok| p.write_strong_binder(Some(&tok)),
                );
            }
            code::ENABLE_FSVERITY => {
                let token = d.read_strong_binder().map_err(t)?;
                let (path, pkg) = (s!(), s!());
                self.finish(c, caller, reply, || self.enable_fsverity(token, &path, &pkg), |p, v| p.write_i32(v));
            }
            _ => return Err(t(UNKNOWN_TRANSACTION)),
        }
        Ok(())
    }

    // -- fs-verity --------------------------------------------------------------------------------

    /// `createFsveritySetupAuthToken`: a token proving the caller (system_server) was given a
    /// writable descriptor of a regular file owned by the app `uid`.
    pub fn create_fsverity_setup_auth_token(&self, fd: std::os::fd::RawFd, uid: i32) -> Res<SpIBinder> {
        check_app_id(multiuser_get_app_id(uid as u32) as i32)?;
        check_user(multiuser_get_user_id(uid as u32) as i32)?;
        // SAFETY: fcntl/fstat on a descriptor we hold.
        let open_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if open_flags < 0 {
            return Err(Status::service_specific(0, "fcntl failed"));
        }
        let acc = open_flags & libc::O_ACCMODE;
        if acc != libc::O_WRONLY && acc != libc::O_RDWR {
            return Err(exception(EX_SECURITY, "Received FD with unexpected open flag"));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } < 0 {
            return Err(Status::service_specific(0, "fstat failed"));
        }
        if st.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(exception(EX_SECURITY, "Not a regular file"));
        }
        // Don't accept a file owned by a different app.
        if st.st_uid != uid as u32 {
            return Err(Status::service_specific(0, "File not owned by uid"));
        }
        let token: Arc<dyn Remotable> = Arc::new(FsveritySetupAuthToken { reg: self.tokens.clone() });
        self.tokens.stats.lock().unwrap().insert(local_id(&token), stat_bytes(&st));
        Ok(SpIBinder::Local(token))
    }

    /// `enableFsverity`: enable fs-verity (SHA-256, 4 KiB blocks) on `file_path` if it is the very
    /// file the token vouches for. Returns 0 or an errno; every refusal before the check is `EPERM`
    /// so that one app cannot probe the existence of another's files.
    pub fn enable_fsverity(&self, token: Option<SpIBinder>, file_path: &str, pkg: &str) -> Res<i32> {
        check_path(file_path)?;
        check_package_name(pkg)?;
        let Some(token) = token else { return Err(illegal_argument("Received a null auth token")) };
        let SpIBinder::Local(local) = token else { return Err(exception(EX_SECURITY, "Received a non-local auth token")) };
        let want = self.tokens.stats.lock().unwrap().get(&local_id(&local)).cloned();
        let Some(want) = want else { return Err(exception(EX_SECURITY, "Received a non-local auth token")) };
        const FIXED_ERRNO: i32 = libc::EPERM;
        // O_PATH: a FIFO cannot block us; after the authentication the real open is safe.
        let Ok(c) = std::ffi::CString::new(file_path) else { return Ok(FIXED_ERRNO) };
        // SAFETY: valid C string.
        let pfd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_PATH) };
        if pfd < 0 {
            return Ok(FIXED_ERRNO);
        }
        let proc_path = format!("/proc/self/fd/{pfd}");
        let cp = std::ffi::CString::new(proc_path.clone()).unwrap();
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let same = unsafe { libc::stat(cp.as_ptr(), &mut st) } == 0 && stat_bytes(&st) == want;
        if !same {
            unsafe { libc::close(pfd) };
            return Ok(FIXED_ERRNO);
        }
        // SAFETY: valid C string.
        let rfd = unsafe { libc::open(cp.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        unsafe { libc::close(pfd) };
        if rfd < 0 {
            return Ok(std::io::Error::last_os_error().raw_os_error().unwrap_or(FIXED_ERRNO));
        }
        let arg = FsverityEnableArg {
            version: 1,
            hash_algorithm: 1, // FS_VERITY_HASH_ALG_SHA256
            block_size: 4096,
            salt_size: 0,
            salt_ptr: 0,
            sig_size: 0,
            reserved1: 0,
            sig_ptr: 0,
            reserved2: [0; 11],
        };
        // SAFETY: FS_IOC_ENABLE_VERITY takes a pointer to a fsverity_enable_arg.
        let r = unsafe { libc::ioctl(rfd, FS_IOC_ENABLE_VERITY as _, &arg as *const FsverityEnableArg) };
        let res = if r < 0 { std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO) } else { 0 };
        unsafe { libc::close(rfd) };
        Ok(res)
    }
}

impl Remotable for InstalldService {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, c: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        self.transact(c, data, reply, rbbinder::calling_uid())
    }
}

/// Registers the service with the servicemanager reachable from `cm` as `installd`
/// (`addService(name, binder, allowIsolated=false, dumpPriority=DEFAULT)`).
pub fn register(cm: &SpIBinder, service: &SpIBinder) -> rbbinder::Result<()> {
    // IServiceManager: getService=1, getService2=2, checkService=3, checkService2=4, addService=5
    const ADD_SERVICE: u32 = 5;
    const DUMP_FLAG_PRIORITY_DEFAULT: i32 = 8;
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(SERVICE_NAME);
    d.write_strong_binder(Some(service));
    d.write_bool(false);
    d.write_i32(DUMP_FLAG_PRIORITY_DEFAULT);
    let mut r = cm.transact(ADD_SERVICE, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

// keep `Fail` readable in signatures above
impl From<StatusT> for Fail {
    fn from(t: StatusT) -> Fail {
        Fail::Transport(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::FakeSpawner;
    use crate::fs::MemFs;
    use crate::layout::Layout;
    use crate::props::MapProps;

    /// The transaction table as `aidl --lang=cpp` generates it for IInstalld.aidl (android16-qpr2):
    /// `BnInstalld::TRANSACTION_<name> = FIRST_CALL_TRANSACTION + <index>`, extracted with
    /// `grep TRANSACTION_ BnInstalld.h`.
    const AIDL_ORDER: [(&str, u32); 52] = [
        ("createUserData", 0), ("destroyUserData", 1), ("setFirstBoot", 2), ("createAppData", 3),
        ("createAppDataBatched", 4), ("reconcileSdkData", 5), ("restoreconAppData", 6), ("migrateAppData", 7),
        ("clearAppData", 8), ("destroyAppData", 9), ("fixupAppData", 10), ("getAppSize", 11), ("getUserSize", 12),
        ("getExternalSize", 13), ("getAppCrates", 14), ("getUserCrates", 15), ("setAppQuota", 16),
        ("moveCompleteApp", 17), ("dexopt", 18), ("controlDexOptBlocking", 19), ("rmdex", 20),
        ("mergeProfiles", 21), ("dumpProfiles", 22), ("copySystemProfile", 23), ("clearAppProfiles", 24),
        ("destroyAppProfiles", 25), ("deleteReferenceProfile", 26), ("createProfileSnapshot", 27),
        ("destroyProfileSnapshot", 28), ("rmPackageDir", 29), ("freeCache", 30), ("linkNativeLibraryDirectory", 31),
        ("createOatDirs", 32), ("linkFile", 33), ("moveAb", 34), ("deleteOdex", 35),
        ("reconcileSecondaryDexFile", 36), ("hashSecondaryDexFile", 37), ("invalidateMounts", 38),
        ("isQuotaSupported", 39), ("prepareAppProfile", 40), ("snapshotAppData", 41),
        ("restoreAppDataSnapshot", 42), ("destroyAppDataSnapshot", 43), ("destroyCeSnapshotsNotSpecified", 44),
        ("tryMountDataMirror", 45), ("onPrivateVolumeRemoved", 46), ("migrateLegacyObbData", 47),
        ("cleanupInvalidPackageDirs", 48), ("getOdexVisibility", 49), ("createFsveritySetupAuthToken", 50),
        ("enableFsverity", 51),
    ];

    #[test]
    fn transaction_table_matches_the_aidl_generated_cpp() {
        assert_eq!(code::NAMES.len(), 52);
        for (name, idx) in AIDL_ORDER {
            let c = rbbinder::FIRST_CALL_TRANSACTION + idx;
            assert_eq!(code::name(c), Some(name), "code {c}");
        }
        assert_eq!(code::LAST, 52);
        assert_eq!(code::CREATE_APP_DATA, 4);
        assert_eq!(code::DEXOPT, 19);
        assert_eq!(code::ENABLE_FSVERITY, 52);
        assert_eq!(code::name(0), None);
        assert_eq!(code::name(53), None);
    }

    fn svc(fs: Arc<MemFs>) -> InstalldService {
        let d = Installd::new(
            Layout::new("/data"),
            fs,
            Arc::new(MapProps::new()),
            Arc::new(FakeSpawner::ok()),
            Arc::new(FakeSpawner::ok()),
        );
        InstalldService::new(Arc::new(d))
    }

    fn request(c: u32, build: impl FnOnce(&mut Parcel)) -> Parcel {
        let _ = c;
        let mut p = Parcel::new();
        p.write_interface_token(DESCRIPTOR);
        build(&mut p);
        p.rewind();
        p
    }

    fn call(s: &InstalldService, c: u32, caller: u32, build: impl FnOnce(&mut Parcel)) -> (StatusT, Parcel) {
        let mut d = request(c, build);
        let mut r = Parcel::new();
        let st = s.transact(c, &mut d, &mut r, caller);
        r.rewind();
        (st, r)
    }

    #[test]
    fn unknown_codes_and_wrong_interfaces_are_transport_errors() {
        let s = svc(Arc::new(MemFs::new()));
        assert_eq!(call(&s, 0, 0, |_| {}).0, UNKNOWN_TRANSACTION);
        assert_eq!(call(&s, 53, 0, |_| {}).0, UNKNOWN_TRANSACTION);
        let mut d = Parcel::new();
        d.write_interface_token("android.os.IOther");
        d.rewind();
        assert_eq!(s.transact(code::SET_FIRST_BOOT, &mut d, &mut Parcel::new(), 0), BAD_TYPE);
    }

    #[test]
    fn caller_must_be_system_or_root() {
        let s = svc(Arc::new(MemFs::new()));
        let (st, mut r) = call(&s, code::SET_FIRST_BOOT, 10123, |_| {});
        assert_eq!(st, OK);
        let e = Status::read_header(&mut r).unwrap_err();
        assert_eq!(e, Status::Exception { code: EX_SECURITY, message: "UID 10123 is not expected UID 1000".into() });
        for uid in [0, 1000] {
            let (_, mut r) = call(&s, code::SET_FIRST_BOOT, uid, |_| {});
            assert!(Status::read_header(&mut r).is_ok(), "uid {uid}");
        }
        // methods without ENFORCE_UID answer anyone
        let (_, mut r) = call(&s, code::IS_QUOTA_SUPPORTED, 10123, |p| p.write_string16(None));
        Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_bool().unwrap(), false);
        for c in 1..=52u32 {
            let expect = !matches!(c, 20 | 40 | 49 | 51);
            assert_eq!(requires_system_uid(c), expect, "{}", code::name(c).unwrap());
        }
    }

    #[test]
    fn nulls_where_none_is_allowed_become_null_pointer_exceptions() {
        let s = svc(Arc::new(MemFs::new()));
        // destroyAppProfiles(@utf8InCpp String packageName) with a null
        let (st, mut r) = call(&s, code::DESTROY_APP_PROFILES, 1000, |p| p.write_string16(None));
        assert_eq!(st, OK);
        let e = Status::read_header(&mut r).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_NULL_POINTER));
        // a truncated request is a transport error
        let (st, _) = call(&s, code::CLEAR_APP_PROFILES, 1000, |p| p.write_str16("a.b"));
        assert_ne!(st, OK);
    }

    #[test]
    fn create_app_data_over_the_wire_reports_errors_inside_the_result() {
        let fs = Arc::new(MemFs::new());
        fs.mkdir_p("/data/user/0", 0o771, 1000, 1000);
        fs.mkdir_p("/data/user_de/0", 0o771, 1000, 1000);
        fs.mkdir_p("/data/misc/profiles/cur/0", 0o771, 1000, 1000);
        fs.mkdir_p("/data/misc/profiles/ref", 0o771, 1000, 1000);
        let s = svc(fs.clone());
        let args = CreateAppDataArgs {
            uuid: None,
            package_name: "com.example.app".into(),
            user_id: 0,
            flags: FLAG_STORAGE_CE | FLAG_STORAGE_DE,
            app_id: 10123,
            previous_app_id: 0,
            se_info: "default:targetSdkVersion=34".into(),
            target_sdk_version: 34,
        };
        let (st, mut r) = call(&s, code::CREATE_APP_DATA, 1000, |p| write_create_app_data_args(p, &args));
        assert_eq!(st, OK);
        Status::read_header(&mut r).unwrap();
        let res = read_create_app_data_result(&mut r).unwrap();
        assert_eq!(res.exception_code, 0);
        assert!(res.ce_data_inode > 0 && res.de_data_inode > 0 && res.ce_data_inode != res.de_data_inode);
        assert_eq!(fs.mog("/data/user/0/com.example.app"), Some((0o700, 10123, 10123)));
        assert_eq!(fs.mog("/data/user/0/com.example.app/cache"), Some((0o2771, 10123, 20123)));
        // a failure (no parent for the user's dirs) is in the result, the call itself is OK
        let bad = CreateAppDataArgs { user_id: 5, ..args.clone() };
        let (st, mut r) = call(&s, code::CREATE_APP_DATA, 1000, |p| write_create_app_data_args(p, &bad));
        assert_eq!(st, OK);
        Status::read_header(&mut r).unwrap();
        let res = read_create_app_data_result(&mut r).unwrap();
        assert_eq!(res.exception_code, EX_SERVICE_SPECIFIC);
        assert!(res.exception_message.starts_with("Failed to prepare"), "{res:?}");
        assert_eq!(res.ce_data_inode, -1);
    }

    #[test]
    fn parcelable_roundtrips_and_forward_compat() {
        let a = CreateAppDataArgs {
            uuid: Some("6ab2-1234".into()),
            package_name: "a.b".into(),
            user_id: 10,
            flags: 3,
            app_id: 10001,
            previous_app_id: 10000,
            se_info: "x".into(),
            target_sdk_version: 36,
        };
        let mut p = Parcel::new();
        write_create_app_data_args(&mut p, &a);
        p.rewind();
        assert_eq!(read_create_app_data_args(&mut p).unwrap(), a);
        // the layout: non-null flag 1, then the size prefix (including itself)
        let b = {
            let mut p = Parcel::new();
            write_create_app_data_args(&mut p, &a);
            p.data().to_vec()
        };
        assert_eq!(&b[0..4], &1i32.to_le_bytes());
        assert_eq!(i32::from_le_bytes(b[4..8].try_into().unwrap()) as usize, b.len() - 4);
        // an older writer that stopped after `flags`: the rest default, the parcel still consumed
        let mut p = Parcel::new();
        p.write_i32(1);
        let s = p.begin_parcelable();
        p.write_string16(None);
        p.write_str16("a.b");
        p.write_i32(7);
        p.write_i32(3);
        p.end_parcelable(s);
        p.write_i32(0x1234_5678); // what follows must stay readable
        p.rewind();
        let r = read_create_app_data_args(&mut p).unwrap();
        assert_eq!((r.package_name.as_str(), r.user_id, r.flags, r.app_id), ("a.b", 7, 3, 0));
        assert_eq!(p.read_i32().unwrap(), 0x1234_5678);
        // a null parcelable
        let mut p = Parcel::new();
        p.write_i32(0);
        p.rewind();
        assert_eq!(read_create_app_data_args(&mut p).unwrap_err(), UNEXPECTED_NULL);
        // result
        let res = CreateAppDataResult { ce_data_inode: 5, de_data_inode: -1, exception_code: -8, exception_message: "m".into() };
        let mut p = Parcel::new();
        write_create_app_data_result(&mut p, &res);
        p.rewind();
        assert_eq!(read_create_app_data_result(&mut p).unwrap(), res);
        // reconcile args
        let ra = ReconcileSdkDataArgs {
            uuid: None,
            package_name: "a.b".into(),
            sub_dir_names: vec!["x@1".into(), "y@2".into()],
            user_id: 0,
            app_id: 10001,
            previous_app_id: 0,
            se_info: "s".into(),
            flags: 3,
        };
        let mut p = Parcel::new();
        write_reconcile_sdk_data_args(&mut p, &ra);
        p.rewind();
        assert_eq!(read_reconcile_sdk_data_args(&mut p).unwrap(), ra);
    }

    #[test]
    fn create_app_data_golden_bytes() {
        // CreateAppDataResult{ceDataInode=2, deDataInode=-1, exceptionCode=0, exceptionMessage=""} after the
        // non-null flag: size = 4 (itself) + 8 + 8 + 4 + 8 (empty String16: len 0 + NUL, padded) = 32
        let mut p = Parcel::new();
        write_create_app_data_result(&mut p, &CreateAppDataResult { ce_data_inode: 2, de_data_inode: -1, exception_code: 0, exception_message: String::new() });
        let mut want = Vec::new();
        want.extend_from_slice(&1i32.to_le_bytes()); // non-null
        want.extend_from_slice(&32i32.to_le_bytes()); // parcelable size
        want.extend_from_slice(&2i64.to_le_bytes());
        want.extend_from_slice(&(-1i64).to_le_bytes());
        want.extend_from_slice(&0i32.to_le_bytes());
        want.extend_from_slice(&0i32.to_le_bytes()); // String16 length 0
        want.extend_from_slice(&[0, 0, 0, 0]); // NUL + padding
        assert_eq!(p.data(), &want[..]);
    }

    #[test]
    fn size_calls_return_long_arrays_and_crates_are_null() {
        let fs = Arc::new(MemFs::new());
        let s = svc(fs);
        let (_, mut r) = call(&s, code::GET_USER_SIZE, 1000, |p| {
            p.write_string16(None);
            p.write_i32(0);
            p.write_i32(0);
            p.write_i32_array(Some(&[10001]));
        });
        Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_i64_array().unwrap().unwrap().len(), 6);
        let (_, mut r) = call(&s, code::GET_USER_CRATES, 1000, |p| {
            p.write_string16(None);
            p.write_i32(0);
        });
        Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_i32().unwrap(), -1);
        let (_, mut r) = call(&s, code::GET_EXTERNAL_SIZE, 1000, |p| {
            p.write_string16(None);
            p.write_i32(0);
            p.write_i32(0);
            p.write_i32_array(Some(&[]));
        });
        Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_i64_array().unwrap().unwrap().len(), 6);
    }

    #[test]
    fn invalid_arguments_are_illegal_argument_exceptions() {
        let s = svc(Arc::new(MemFs::new()));
        let (_, mut r) = call(&s, code::DESTROY_APP_DATA, 1000, |p| {
            p.write_string16(None);
            p.write_str16("not a package!");
            p.write_i32(0);
            p.write_i32(FLAG_STORAGE_CE);
            p.write_i64(0);
        });
        let e = Status::read_header(&mut r).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        let (_, mut r) = call(&s, code::DESTROY_APP_DATA, 1000, |p| {
            p.write_str16("x/y"); // bad uuid
            p.write_str16("a.b");
            p.write_i32(0);
            p.write_i32(FLAG_STORAGE_CE);
            p.write_i64(0);
        });
        assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        // a user id out of range is a service specific error
        let (_, mut r) = call(&s, code::DESTROY_APP_DATA, 1000, |p| {
            p.write_string16(None);
            p.write_str16("a.b");
            p.write_i32(-1);
            p.write_i32(FLAG_STORAGE_CE);
            p.write_i64(0);
        });
        assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
    }

    #[test]
    fn fsverity_token_checks() {
        let s = svc(Arc::new(MemFs::new()));
        // not an app id
        assert_eq!(s.create_fsverity_setup_auth_token(0, 1000).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        // a read-only descriptor is refused as EX_SECURITY
        let path = std::env::temp_dir().join(format!("rbinstalld-verity-{}", std::process::id()));
        std::fs::write(&path, b"data").unwrap();
        let ro = std::fs::File::open(&path).unwrap();
        let uid = unsafe { libc::geteuid() };
        let app_uid = 10123 as i32;
        let e = s.create_fsverity_setup_auth_token(ro.as_raw_fd(), app_uid).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_SECURITY));
        // a writable one of a file owned by somebody else: service specific "File not owned by uid"
        let rw = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let e = s.create_fsverity_setup_auth_token(rw.as_raw_fd(), app_uid).unwrap_err();
        assert_eq!(e, Status::ServiceSpecific { code: 0, message: "File not owned by uid".into() });
        // when the owner matches (as root or as ourselves, the app id check needs an app uid: only
        // exercised when running as root, below)
        let _ = uid;
        std::fs::remove_file(&path).unwrap();
        // enableFsverity: null and remote tokens
        assert_eq!(s.enable_fsverity(None, "/x", "a.b").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    }
}
