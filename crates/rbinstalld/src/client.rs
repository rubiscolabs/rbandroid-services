//! A typed client of `android.os.IInstalld`: what the Rust package manager (rbpm) uses to talk to
//! installd, and what the tests use to check the wire format from both ends.
//!
//! One method per `IInstalld` method, with the AIDL's argument order; errors are
//! [`rbbinder::Status`] (a transport error, an exception, or a service specific error with the
//! errno installd reports), exactly what Java's `Installer.java` turns into an `InstallerException`.

use std::os::fd::AsFd;

use rbbinder::{Parcel, SpIBinder, Status};

use crate::service::*;
use crate::types::*;

type R<T> = rbbinder::Result<T>;

#[derive(Clone)]
pub struct InstalldClient {
    b: SpIBinder,
}

fn nstr(p: &mut Parcel, v: Option<&str>) {
    p.write_string16(v)
}
fn str_vec(p: &mut Parcel, v: &[String]) {
    let o: Vec<Option<String>> = v.iter().cloned().map(Some).collect();
    p.write_string_array(Some(&o));
}
fn rd(e: i32) -> Status {
    Status::Transport(e)
}

impl InstalldClient {
    pub fn new(b: SpIBinder) -> InstalldClient {
        InstalldClient { b }
    }

    /// Looks `installd` up in the servicemanager reachable from `cm` (`getService(name)`).
    pub fn connect(cm: &SpIBinder) -> R<Option<InstalldClient>> {
        let mut d = Parcel::new();
        d.write_interface_token("android.os.IServiceManager");
        d.write_str16(SERVICE_NAME);
        let mut r = cm.transact(1, &d, 0).map_err(rd)?;
        Status::read_header(&mut r)?;
        Ok(r.read_strong_binder().map_err(rd)?.map(InstalldClient::new))
    }

    pub fn binder(&self) -> &SpIBinder {
        &self.b
    }

    fn call(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> R<Parcel> {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        build(&mut d);
        let mut r = self.b.transact(code, &d, 0).map_err(rd)?;
        Status::read_header(&mut r)?;
        Ok(r)
    }

    fn call_void(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> R<()> {
        self.call(code, build).map(|_| ())
    }

    pub fn create_user_data(&self, uuid: Option<&str>, user_id: i32, user_serial: i32, flags: i32) -> R<()> {
        self.call_void(code::CREATE_USER_DATA, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32(user_serial);
            p.write_i32(flags);
        })
    }
    pub fn destroy_user_data(&self, uuid: Option<&str>, user_id: i32, flags: i32) -> R<()> {
        self.call_void(code::DESTROY_USER_DATA, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32(flags);
        })
    }
    pub fn set_first_boot(&self) -> R<()> {
        self.call_void(code::SET_FIRST_BOOT, |_| {})
    }
    pub fn create_app_data(&self, args: &CreateAppDataArgs) -> R<CreateAppDataResult> {
        let mut r = self.call(code::CREATE_APP_DATA, |p| write_create_app_data_args(p, args))?;
        read_create_app_data_result(&mut r).map_err(rd)
    }
    pub fn create_app_data_batched(&self, args: &[CreateAppDataArgs]) -> R<Vec<CreateAppDataResult>> {
        let mut r = self.call(code::CREATE_APP_DATA_BATCHED, |p| {
            p.write_i32(args.len() as i32);
            for a in args {
                write_create_app_data_args(p, a);
            }
        })?;
        let n = r.read_i32().map_err(rd)?;
        (0..n.max(0)).map(|_| read_create_app_data_result(&mut r).map_err(rd)).collect()
    }
    pub fn reconcile_sdk_data(&self, args: &ReconcileSdkDataArgs) -> R<()> {
        self.call_void(code::RECONCILE_SDK_DATA, |p| write_reconcile_sdk_data_args(p, args))
    }
    pub fn restorecon_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32, app_id: i32, se_info: &str) -> R<()> {
        self.call_void(code::RESTORECON_APP_DATA, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i32(flags);
            p.write_i32(app_id);
            p.write_str16(se_info);
        })
    }
    pub fn migrate_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32) -> R<()> {
        self.call_void(code::MIGRATE_APP_DATA, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i32(flags);
        })
    }
    pub fn clear_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32, ce_data_inode: i64) -> R<()> {
        self.call_void(code::CLEAR_APP_DATA, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i32(flags);
            p.write_i64(ce_data_inode);
        })
    }
    pub fn destroy_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, flags: i32, ce_data_inode: i64) -> R<()> {
        self.call_void(code::DESTROY_APP_DATA, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i32(flags);
            p.write_i64(ce_data_inode);
        })
    }
    pub fn fixup_app_data(&self, uuid: Option<&str>, flags: i32) -> R<()> {
        self.call_void(code::FIXUP_APP_DATA, |p| {
            nstr(p, uuid);
            p.write_i32(flags);
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn get_app_size(
        &self,
        uuid: Option<&str>,
        package_names: &[String],
        user_id: i32,
        flags: i32,
        app_id: i32,
        ce_data_inodes: &[i64],
        code_paths: &[String],
    ) -> R<Vec<i64>> {
        let mut r = self.call(code::GET_APP_SIZE, |p| {
            nstr(p, uuid);
            str_vec(p, package_names);
            p.write_i32(user_id);
            p.write_i32(flags);
            p.write_i32(app_id);
            p.write_i64_array(Some(ce_data_inodes));
            str_vec(p, code_paths);
        })?;
        Ok(r.read_i64_array().map_err(rd)?.unwrap_or_default())
    }
    pub fn get_user_size(&self, uuid: Option<&str>, user_id: i32, flags: i32, app_ids: &[i32]) -> R<Vec<i64>> {
        let mut r = self.call(code::GET_USER_SIZE, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32(flags);
            p.write_i32_array(Some(app_ids));
        })?;
        Ok(r.read_i64_array().map_err(rd)?.unwrap_or_default())
    }
    pub fn get_external_size(&self, uuid: Option<&str>, user_id: i32, flags: i32, app_ids: &[i32]) -> R<Vec<i64>> {
        let mut r = self.call(code::GET_EXTERNAL_SIZE, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32(flags);
            p.write_i32_array(Some(app_ids));
        })?;
        Ok(r.read_i64_array().map_err(rd)?.unwrap_or_default())
    }
    /// `getAppCrates`: installd answers a null array (crates are compiled out); `None` here.
    pub fn get_app_crates(&self, uuid: Option<&str>, package_names: &[String], user_id: i32) -> R<Option<i32>> {
        let mut r = self.call(code::GET_APP_CRATES, |p| {
            nstr(p, uuid);
            str_vec(p, package_names);
            p.write_i32(user_id);
        })?;
        let n = r.read_i32().map_err(rd)?;
        Ok((n >= 0).then_some(n))
    }
    pub fn get_user_crates(&self, uuid: Option<&str>, user_id: i32) -> R<Option<i32>> {
        let mut r = self.call(code::GET_USER_CRATES, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
        })?;
        let n = r.read_i32().map_err(rd)?;
        Ok((n >= 0).then_some(n))
    }
    pub fn set_app_quota(&self, uuid: Option<&str>, user_id: i32, app_id: i32, cache_quota: i64) -> R<()> {
        self.call_void(code::SET_APP_QUOTA, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32(app_id);
            p.write_i64(cache_quota);
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn move_complete_app(
        &self,
        from_uuid: Option<&str>,
        to_uuid: Option<&str>,
        pkg: &str,
        app_id: i32,
        se_info: &str,
        target_sdk_version: i32,
        from_code_path: &str,
    ) -> R<()> {
        self.call_void(code::MOVE_COMPLETE_APP, |p| {
            nstr(p, from_uuid);
            nstr(p, to_uuid);
            p.write_str16(pkg);
            p.write_i32(app_id);
            p.write_str16(se_info);
            p.write_i32(target_sdk_version);
            p.write_str16(from_code_path);
        })
    }
    /// `dexopt`: `Ok(false)` = cancelled by `controlDexOptBlocking`.
    pub fn dexopt(&self, a: &DexoptArgs) -> R<bool> {
        let mut r = self.call(code::DEXOPT, |p| {
            p.write_str16(&a.apk_path);
            p.write_i32(a.uid);
            p.write_str16(&a.package_name);
            p.write_str16(&a.instruction_set);
            p.write_i32(a.dexopt_needed);
            nstr(p, a.output_path.as_deref());
            p.write_i32(a.dex_flags);
            p.write_str16(&a.compiler_filter);
            nstr(p, a.uuid.as_deref());
            nstr(p, a.class_loader_context.as_deref());
            nstr(p, a.se_info.as_deref());
            p.write_bool(a.downgrade);
            p.write_i32(a.target_sdk_version);
            nstr(p, a.profile_name.as_deref());
            nstr(p, a.dex_metadata_path.as_deref());
            nstr(p, a.compilation_reason.as_deref());
        })?;
        r.read_bool().map_err(rd)
    }
    pub fn control_dexopt_blocking(&self, block: bool) -> R<()> {
        self.call_void(code::CONTROL_DEXOPT_BLOCKING, |p| p.write_bool(block))
    }
    pub fn rmdex(&self, code_path: &str, instruction_set: &str) -> R<()> {
        self.call_void(code::RMDEX, |p| {
            p.write_str16(code_path);
            p.write_str16(instruction_set);
        })
    }
    pub fn merge_profiles(&self, uid: i32, pkg: &str, profile_name: &str) -> R<i32> {
        let mut r = self.call(code::MERGE_PROFILES, |p| {
            p.write_i32(uid);
            p.write_str16(pkg);
            p.write_str16(profile_name);
        })?;
        r.read_i32().map_err(rd)
    }
    pub fn dump_profiles(&self, uid: i32, pkg: &str, profile_name: &str, code_path: &str, dump_classes_and_methods: bool) -> R<bool> {
        let mut r = self.call(code::DUMP_PROFILES, |p| {
            p.write_i32(uid);
            p.write_str16(pkg);
            p.write_str16(profile_name);
            p.write_str16(code_path);
            p.write_bool(dump_classes_and_methods);
        })?;
        r.read_bool().map_err(rd)
    }
    pub fn copy_system_profile(&self, system_profile: &str, uid: i32, pkg: &str, profile_name: &str) -> R<bool> {
        let mut r = self.call(code::COPY_SYSTEM_PROFILE, |p| {
            p.write_str16(system_profile);
            p.write_i32(uid);
            p.write_str16(pkg);
            p.write_str16(profile_name);
        })?;
        r.read_bool().map_err(rd)
    }
    pub fn clear_app_profiles(&self, pkg: &str, profile_name: &str) -> R<()> {
        self.call_void(code::CLEAR_APP_PROFILES, |p| {
            p.write_str16(pkg);
            p.write_str16(profile_name);
        })
    }
    pub fn destroy_app_profiles(&self, pkg: &str) -> R<()> {
        self.call_void(code::DESTROY_APP_PROFILES, |p| p.write_str16(pkg))
    }
    pub fn delete_reference_profile(&self, pkg: &str, profile_name: &str) -> R<()> {
        self.call_void(code::DELETE_REFERENCE_PROFILE, |p| {
            p.write_str16(pkg);
            p.write_str16(profile_name);
        })
    }
    pub fn create_profile_snapshot(&self, app_id: i32, pkg: &str, profile_name: &str, classpath: &str) -> R<bool> {
        let mut r = self.call(code::CREATE_PROFILE_SNAPSHOT, |p| {
            p.write_i32(app_id);
            p.write_str16(pkg);
            p.write_str16(profile_name);
            p.write_str16(classpath);
        })?;
        r.read_bool().map_err(rd)
    }
    pub fn destroy_profile_snapshot(&self, pkg: &str, profile_name: &str) -> R<()> {
        self.call_void(code::DESTROY_PROFILE_SNAPSHOT, |p| {
            p.write_str16(pkg);
            p.write_str16(profile_name);
        })
    }
    pub fn rm_package_dir(&self, pkg: &str, package_dir: &str) -> R<()> {
        self.call_void(code::RM_PACKAGE_DIR, |p| {
            p.write_str16(pkg);
            p.write_str16(package_dir);
        })
    }
    pub fn free_cache(&self, uuid: Option<&str>, target_free_bytes: i64, flags: i32) -> R<()> {
        self.call_void(code::FREE_CACHE, |p| {
            nstr(p, uuid);
            p.write_i64(target_free_bytes);
            p.write_i32(flags);
        })
    }
    pub fn link_native_library_directory(&self, uuid: Option<&str>, pkg: &str, native_lib_path32: &str, user_id: i32) -> R<()> {
        self.call_void(code::LINK_NATIVE_LIBRARY_DIRECTORY, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_str16(native_lib_path32);
            p.write_i32(user_id);
        })
    }
    pub fn create_oat_dirs(&self, pkg: &str, oat_dir: &str, oat_sub_dirs: &[String]) -> R<()> {
        self.call_void(code::CREATE_OAT_DIRS, |p| {
            p.write_str16(pkg);
            p.write_str16(oat_dir);
            str_vec(p, oat_sub_dirs);
        })
    }
    pub fn link_file(&self, pkg: &str, relative_path: &str, from_base: &str, to_base: &str) -> R<()> {
        self.call_void(code::LINK_FILE, |p| {
            p.write_str16(pkg);
            p.write_str16(relative_path);
            p.write_str16(from_base);
            p.write_str16(to_base);
        })
    }
    pub fn move_ab(&self, pkg: &str, apk_path: &str, instruction_set: &str, output_path: &str) -> R<()> {
        self.call_void(code::MOVE_AB, |p| {
            p.write_str16(pkg);
            p.write_str16(apk_path);
            p.write_str16(instruction_set);
            p.write_str16(output_path);
        })
    }
    pub fn delete_odex(&self, pkg: &str, apk_path: &str, instruction_set: &str, output_path: Option<&str>) -> R<i64> {
        let mut r = self.call(code::DELETE_ODEX, |p| {
            p.write_str16(pkg);
            p.write_str16(apk_path);
            p.write_str16(instruction_set);
            nstr(p, output_path);
        })?;
        r.read_i64().map_err(rd)
    }
    pub fn reconcile_secondary_dex_file(
        &self,
        dex_path: &str,
        pkg: &str,
        uid: i32,
        isas: &[String],
        volume_uuid: Option<&str>,
        storage_flag: i32,
    ) -> R<bool> {
        let mut r = self.call(code::RECONCILE_SECONDARY_DEX_FILE, |p| {
            p.write_str16(dex_path);
            p.write_str16(pkg);
            p.write_i32(uid);
            str_vec(p, isas);
            nstr(p, volume_uuid);
            p.write_i32(storage_flag);
        })?;
        r.read_bool().map_err(rd)
    }
    pub fn hash_secondary_dex_file(&self, dex_path: &str, pkg: &str, uid: i32, volume_uuid: Option<&str>, storage_flag: i32) -> R<Vec<u8>> {
        let mut r = self.call(code::HASH_SECONDARY_DEX_FILE, |p| {
            p.write_str16(dex_path);
            p.write_str16(pkg);
            p.write_i32(uid);
            nstr(p, volume_uuid);
            p.write_i32(storage_flag);
        })?;
        Ok(r.read_byte_array().map_err(rd)?.unwrap_or_default())
    }
    pub fn invalidate_mounts(&self) -> R<()> {
        self.call_void(code::INVALIDATE_MOUNTS, |_| {})
    }
    pub fn is_quota_supported(&self, uuid: Option<&str>) -> R<bool> {
        let mut r = self.call(code::IS_QUOTA_SUPPORTED, |p| nstr(p, uuid))?;
        r.read_bool().map_err(rd)
    }
    pub fn prepare_app_profile(
        &self,
        pkg: &str,
        user_id: i32,
        app_id: i32,
        profile_name: &str,
        code_path: &str,
        dex_metadata: Option<&str>,
    ) -> R<bool> {
        let mut r = self.call(code::PREPARE_APP_PROFILE, |p| {
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i32(app_id);
            p.write_str16(profile_name);
            p.write_str16(code_path);
            nstr(p, dex_metadata);
        })?;
        r.read_bool().map_err(rd)
    }
    pub fn snapshot_app_data(&self, uuid: Option<&str>, pkg: &str, user_id: i32, snapshot_id: i32, storage_flags: i32) -> R<i64> {
        let mut r = self.call(code::SNAPSHOT_APP_DATA, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i32(snapshot_id);
            p.write_i32(storage_flags);
        })?;
        r.read_i64().map_err(rd)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn restore_app_data_snapshot(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        app_id: i32,
        se_info: &str,
        user: i32,
        snapshot_id: i32,
        storage_flags: i32,
    ) -> R<()> {
        self.call_void(code::RESTORE_APP_DATA_SNAPSHOT, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(app_id);
            p.write_str16(se_info);
            p.write_i32(user);
            p.write_i32(snapshot_id);
            p.write_i32(storage_flags);
        })
    }
    pub fn destroy_app_data_snapshot(
        &self,
        uuid: Option<&str>,
        pkg: &str,
        user_id: i32,
        ce_snapshot_inode: i64,
        snapshot_id: i32,
        storage_flags: i32,
    ) -> R<()> {
        self.call_void(code::DESTROY_APP_DATA_SNAPSHOT, |p| {
            nstr(p, uuid);
            p.write_str16(pkg);
            p.write_i32(user_id);
            p.write_i64(ce_snapshot_inode);
            p.write_i32(snapshot_id);
            p.write_i32(storage_flags);
        })
    }
    pub fn destroy_ce_snapshots_not_specified(&self, uuid: Option<&str>, user_id: i32, retain_snapshot_ids: &[i32]) -> R<()> {
        self.call_void(code::DESTROY_CE_SNAPSHOTS_NOT_SPECIFIED, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32_array(Some(retain_snapshot_ids));
        })
    }
    pub fn try_mount_data_mirror(&self, volume_uuid: Option<&str>) -> R<()> {
        self.call_void(code::TRY_MOUNT_DATA_MIRROR, |p| nstr(p, volume_uuid))
    }
    pub fn on_private_volume_removed(&self, volume_uuid: Option<&str>) -> R<()> {
        self.call_void(code::ON_PRIVATE_VOLUME_REMOVED, |p| nstr(p, volume_uuid))
    }
    pub fn migrate_legacy_obb_data(&self) -> R<()> {
        self.call_void(code::MIGRATE_LEGACY_OBB_DATA, |_| {})
    }
    pub fn cleanup_invalid_package_dirs(&self, uuid: Option<&str>, user_id: i32, flags: i32) -> R<()> {
        self.call_void(code::CLEANUP_INVALID_PACKAGE_DIRS, |p| {
            nstr(p, uuid);
            p.write_i32(user_id);
            p.write_i32(flags);
        })
    }
    pub fn get_odex_visibility(&self, pkg: &str, apk_path: &str, instruction_set: &str, output_path: Option<&str>) -> R<i32> {
        let mut r = self.call(code::GET_ODEX_VISIBILITY, |p| {
            p.write_str16(pkg);
            p.write_str16(apk_path);
            p.write_str16(instruction_set);
            nstr(p, output_path);
        })?;
        r.read_i32().map_err(rd)
    }
    /// `createFsveritySetupAuthToken(authFd, uid)`: the token binder.
    pub fn create_fsverity_setup_auth_token(&self, auth_fd: &impl AsFd, uid: i32) -> R<Option<SpIBinder>> {
        let mut r = self.call(code::CREATE_FSVERITY_SETUP_AUTH_TOKEN, |p| {
            p.write_i32(1); // non-null ParcelFileDescriptor
            p.write_i32(0); // no comm channel
            let _ = p.write_file_descriptor(auth_fd.as_fd());
            p.write_i32(uid);
        })?;
        r.read_strong_binder().map_err(rd)
    }
    /// `enableFsverity(token, path, pkg)`: 0 or an errno.
    pub fn enable_fsverity(&self, token: Option<&SpIBinder>, file_path: &str, pkg: &str) -> R<i32> {
        let mut r = self.call(code::ENABLE_FSVERITY, |p| {
            p.write_strong_binder(token);
            p.write_str16(file_path);
            p.write_str16(pkg);
        })?;
        r.read_i32().map_err(rd)
    }
}
