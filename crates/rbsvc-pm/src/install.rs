//! Registering the package manager with the service manager (the same call `rbserver::sm::add_service` makes),
//! the boot helpers (partition layout, default `Config`) and the production wiring.

use rbbinder::{Parcel, ProcessState, SpIBinder, Status};

use rbpm::Config;
use rbpm::scan::{PartitionKind, ScanPartition};

use crate::service::{Deps, PmService};

/// Service manager name of `android.content.pm.IPackageManager`.
pub const SERVICE_PACKAGE: &str = "package";

/// `dumpsys` priority flags (`IServiceManager.DUMP_FLAG_PRIORITY_DEFAULT`), as rbserver registers.
const DUMP_PRIORITY_DEFAULT: i32 = 1 << 3;
const SM_DESCRIPTOR: &str = "android.os.IServiceManager";
const SM_ADD_SERVICE: u32 = 5;

/// What [`install`] returns.
pub struct Handles {
    pub service: PmService,
    pub package: SpIBinder,
    pub installer: SpIBinder,
}

fn add_service(cm: &SpIBinder, name: &str, service: &SpIBinder) -> Result<(), Status> {
    let mut d = Parcel::new();
    d.write_interface_token(SM_DESCRIPTOR);
    d.write_str16(name);
    d.write_strong_binder(Some(service));
    d.write_bool(true); // allowIsolated: isolated processes may look `package` up
    d.write_i32(DUMP_PRIORITY_DEFAULT);
    let mut r = cm.transact(SM_ADD_SERVICE, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

impl PmService {
    /// The `package` binder (`IPackageManager`).
    pub fn package_binder(&self) -> SpIBinder {
        crate::pm_handlers::build_package_binder(&self.shared)
    }

    /// The `IPackageInstaller` binder `getPackageInstaller()` hands out.
    pub fn installer_binder(&self) -> SpIBinder {
        crate::installer_binder::installer_binder(&self.shared)
    }
}

/// Builds the service and registers `package` with the service manager behind `cm`. The caller boots it
/// (`service.boot(&partitions)`) before or after: a call arriving before the scan sees an empty database.
pub fn install(cm: &SpIBinder, deps: Deps) -> Result<Handles, Status> {
    let service = PmService::new(deps);
    let package = service.package_binder();
    let installer = service.installer_binder();
    add_service(cm, SERVICE_PACKAGE, &package)?;
    Ok(Handles { service, package, installer })
}

/// [`install`] against the context manager of a process state.
pub fn install_with_process_state(ps: &ProcessState, deps: Deps) -> Result<Handles, Status> {
    install(&ps.context_manager(), deps)
}

/// The scan order of `PackagePartitions.getOrderedPartitions` under a root directory (`/` on a device, the extracted
/// rootfs on the dev machine): `<root>/{system,vendor,odm,oem,product,system_ext}/{priv-app,app}`.
pub fn partitions_under(root: &str) -> Vec<ScanPartition> {
    let root = root.trim_end_matches('/');
    let mut v = vec![];
    for (name, kind) in [
        ("system", PartitionKind::System),
        ("vendor", PartitionKind::Vendor),
        ("odm", PartitionKind::Odm),
        ("oem", PartitionKind::Oem),
        ("product", PartitionKind::Product),
        ("system_ext", PartitionKind::SystemExt),
    ] {
        v.push(ScanPartition::new(&format!("{root}/{name}/priv-app"), kind, true));
        v.push(ScanPartition::new(&format!("{root}/{name}/app"), kind, false));
    }
    // APEX packages are scanned by the real PMS before the partitions (`InitAppsHelper.scanApexPackagesTraced`). Only the permission
    // module's apps are taken: `GooglePermissionController` answers `ACTION_REQUEST_PERMISSIONS` (GrantPermissionsActivity), so
    // `Activity.requestPermissions` has a dialog to start (without it: ActivityNotFoundException in the app, found by stage 8).
    v.push(ScanPartition::new(&format!("{root}/apex/com.android.permission/priv-app"), PartitionKind::System, true));
    // the media provider module: `MediaProvider` (authority `media`, the MediaStore database that `Environment`/`MediaStore.insert` of every
    // app ends in; its uid also decides the storage mount modes) and the photo picker. Docs/SYSTEM.md 8.9.
    v.push(ScanPartition::new(&format!("{root}/apex/com.android.mediaprovider/priv-app"), PartitionKind::System, true));
    v
}

/// The partitions to scan plus `<data>/app` for the installed packages (`PackageManagerService` scans `/data/app` last;
/// the core also reads it from its database, the scan only picks up packages dropped there by hand).
pub fn boot_partitions(system_root: &str, data_root: &str) -> Vec<ScanPartition> {
    let mut v = partitions_under(system_root);
    v.push(ScanPartition::new(&format!("{}/app", data_root.trim_end_matches('/')), PartitionKind::Data, false));
    v
}

/// A `Config` for a data root: `<data>/app` for staged and installed code, ABIs of the build target, the Rubisco shell
/// as home and as the package that confirms installs.
pub fn default_config(data_root: &str) -> Config {
    let mut c = Config::default();
    let data = data_root.trim_end_matches('/');
    c.app_dir = format!("{data}/app");
    c.data_dir = data.to_string();
    c.cpu_abis = if cfg!(target_arch = "x86_64") {
        vec!["x86_64".into(), "x86".into()]
    } else {
        vec!["arm64-v8a".into(), "armeabi-v7a".into(), "armeabi".into()]
    };
    c.home_package = Some("rubisco.shell".into());
    c.well_known_packages.insert("package_installer".into(), "rubisco.shell".into());
    // `PackageManager.getPermissionControllerPackageName()`: the APEX app scanned by `partitions_under`
    c.well_known_packages.insert("permission_controller".into(), "com.google.android.permissioncontroller".into());
    // the file picker of this image (DocumentsUIGoogle, signed with Google's own key): it holds MANAGE_DOCUMENTS (rbperm KnownPackage::Documenter)
    c.well_known_packages.insert("documenter".into(), "com.google.android.documentsui".into());
    c
}
