//! [`InstalldApi`] over the typed `rbinstalld` client (a binder call to the `installd` service), plus the native
//! library extraction the package manager does in its own process (`NativeLibraryHelper.copyNativeBinaries`).
//!
//! `Installer.java` mapping (the real `com.android.server.pm.Installer` arguments as the Rust daemon expects them):
//!
//! | rbpm effect | `IInstalld` call |
//! |---|---|
//! | `create_app_data` | `createAppData(CreateAppDataArgs{uuid, packageName, userId, flags, appId, previousAppId = 0, seInfo, targetSdkVersion})`; a non-zero `exceptionCode` in the result is the failure |
//! | `destroy_app_data` | `destroyAppData(uuid, pkg, userId, flags, ceDataInode = 0)` |
//! | `clear_app_data` | `clearAppData(uuid, pkg, userId, FLAG_STORAGE_DE\|CE [\|FLAG_CLEAR_CACHE_ONLY], 0)` |
//! | `dexopt` | one `dexopt(DexoptArgs)` per code path: `DEX2OAT_FROM_SCRATCH`, output `<apk dir>/oat`, flags `BOOTCOMPLETE\|PUBLIC`, filter and reason from the request |

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use rbapk::native::NativeLibs;
use rbapk::zip::{FileSource, ZipArchive};
use rbinstalld::client::InstalldClient;
use rbinstalld::types::{CreateAppDataArgs, DEXOPT_BOOTCOMPLETE, DEXOPT_PUBLIC, DexoptArgs};
use rbpm::consts::{INSTALL_FAILED_CONTAINER_ERROR, INSTALL_FAILED_DEXOPT, INSTALL_FAILED_INTERNAL_ERROR};
use rbpm::host::{CreateAppDataRequest, DexoptRequest, ExtractLibsRequest, HostError, HostResult};

use crate::traits::InstalldApi;

/// `IInstalld.DEX2OAT_FROM_SCRATCH`.
const DEX2OAT_FROM_SCRATCH: i32 = 2;
const FLAG_CLEAR_CACHE_ONLY: i32 = 0x10;

fn herr(code: i32, what: &str, e: impl std::fmt::Display) -> HostError {
    HostError::new(code, &format!("{what}: {e}"))
}

pub struct BinderInstalld {
    client: InstalldClient,
    /// `-Xtarget-sdk-version` for dexopt (the request does not carry the package's target SDK).
    pub default_target_sdk: i32,
}

impl BinderInstalld {
    pub fn new(client: InstalldClient) -> Self {
        BinderInstalld { client, default_target_sdk: 36 }
    }
}

impl InstalldApi for BinderInstalld {
    fn create_app_data(&self, req: &CreateAppDataRequest) -> HostResult {
        let args = CreateAppDataArgs {
            uuid: req.volume_uuid.clone(),
            package_name: req.package.clone(),
            user_id: req.user_id,
            flags: req.flags,
            app_id: req.app_id,
            previous_app_id: 0,
            se_info: req.se_info.clone(),
            target_sdk_version: req.target_sdk,
        };
        let r = self.client.create_app_data(&args).map_err(|e| herr(INSTALL_FAILED_INTERNAL_ERROR, "createAppData", e))?;
        if r.exception_code != 0 {
            return Err(HostError::new(INSTALL_FAILED_INTERNAL_ERROR, &format!("createAppData({}): {}", req.package, r.exception_message)));
        }
        Ok(())
    }

    fn destroy_app_data(&self, package: &str, user_id: i32, flags: i32) -> HostResult {
        self.client.destroy_app_data(None, package, user_id, flags, 0).map_err(|e| herr(INSTALL_FAILED_INTERNAL_ERROR, "destroyAppData", e))
    }

    fn clear_app_data(&self, package: &str, user_id: i32, cache_only: bool) -> HostResult {
        let flags = 0x3 | if cache_only { FLAG_CLEAR_CACHE_ONLY } else { 0 };
        self.client.clear_app_data(None, package, user_id, flags, 0).map_err(|e| herr(INSTALL_FAILED_INTERNAL_ERROR, "clearAppData", e))
    }

    fn dexopt(&self, req: &DexoptRequest) -> HostResult {
        for (k, apk) in req.code_paths.iter().enumerate() {
            // splits without code (`hasCode=false`) are not in `code_paths` (rbpm drops them); installd answers "no dex" with success anyway.
            let dir = Path::new(apk).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            // `DexoptUtils.getClassLoaderContexts` for an app that does not use isolated split loading: the class loader holds the base and every
            // split with code, and a split's dex is compiled against the base and the code splits BEFORE it (`PCL[base:split1]`); the base needs none
            // (dex2oat's default is the empty `PCL[]`). Without it the oat of a split fails the runtime's context check
            // ("ClassLoaderContext classpath size mismatch. expected=0, found=1") and is not used.
            let class_loader_context = (k > 0).then(|| format!("PCL[{}]", req.code_paths[..k].join(":")));
            let mut args = DexoptArgs {
                apk_path: apk.clone(),
                uid: req.uid,
                package_name: req.package.clone(),
                instruction_set: req.isa.clone(),
                dexopt_needed: DEX2OAT_FROM_SCRATCH,
                output_path: Some(format!("{dir}/oat")),
                dex_flags: DEXOPT_BOOTCOMPLETE | DEXOPT_PUBLIC,
                compiler_filter: req.compiler_filter.clone(),
                uuid: None,
                class_loader_context,
                se_info: Some("default".into()),
                downgrade: false,
                target_sdk_version: req.target_sdk,
                profile_name: None,
                dex_metadata_path: None,
                compilation_reason: Some(req.reason.clone()),
            };
            if let Err(e) = self.client.dexopt(&args) {
                // a context installd cannot use must not fail the install: the split is compiled without one (its oat is then simply not matched at runtime)
                if args.class_loader_context.is_none() {
                    return Err(herr(INSTALL_FAILED_DEXOPT, &format!("dexopt {apk}"), e));
                }
                args.class_loader_context = None;
                self.client.dexopt(&args).map_err(|e| herr(INSTALL_FAILED_DEXOPT, &format!("dexopt {apk}"), e))?;
            }
        }
        Ok(())
    }

    fn extract_native_libs(&self, req: &ExtractLibsRequest) -> HostResult {
        extract_native_libs(req)
    }

    fn app_size(&self, package: &str, user_id: i32, app_id: i32, code_paths: &[String]) -> Option<[i64; 6]> {
        let v = self.client.get_app_size(None, &[package.to_string()], user_id, 0x3, app_id, &[0], code_paths).ok()?;
        let mut out = [0i64; 6];
        for (o, x) in out.iter_mut().zip(v.iter()) {
            *o = *x;
        }
        Some(out)
    }
}

/// Copies `lib/<abi>/*.so` of every APK of the request into `lib_dir` (mode 0755 directories and files, as
/// `NativeLibraryHelper` leaves them), skipping entries that are not `lib/<abi>/<file>`.
pub fn extract_native_libs(req: &ExtractLibsRequest) -> HostResult {
    std::fs::create_dir_all(&req.lib_dir).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, "mkdir lib dir", e))?;
    let _ = std::fs::set_permissions(&req.lib_dir, std::fs::Permissions::from_mode(0o755));
    for apk in &req.apk_paths {
        let src = FileSource::open(apk).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, "open apk", e))?;
        let zip = ZipArchive::open(Arc::new(src)).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, "zip", e))?;
        let libs = NativeLibs::scan(&zip).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, "native libs", e))?;
        for lib in libs.libs_for(&req.abi) {
            let Some(entry) = zip.by_name(&lib.path) else { continue };
            let mut rd = zip.reader(entry).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, &lib.path, e))?;
            let dst = format!("{}/{}", req.lib_dir, lib.name);
            let tmp = format!("{dst}.tmp");
            let mut f = std::fs::File::create(&tmp).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, &dst, e))?;
            // streamed: libroblox.so alone is 120 MB
            std::io::copy(&mut rd, &mut f).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, &lib.path, e))?;
            f.flush().map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, &dst, e))?;
            drop(f);
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
            std::fs::rename(&tmp, &dst).map_err(|e| herr(INSTALL_FAILED_CONTAINER_ERROR, &dst, e))?;
        }
    }
    Ok(())
}
