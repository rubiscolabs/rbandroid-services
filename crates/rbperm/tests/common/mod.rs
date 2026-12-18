#![allow(dead_code)]
//! Shared fixtures: a small but realistic platform ("android" package) and a few helpers.

use rbperm::protection::*;
use rbperm::sysconfig::{ParseOptions, Partition};
use rbperm::*;

pub const APP_SIG: &str = "sig:app";
pub const PLATFORM_SIG: &str = "sig:platform";
pub const OTHER_SIG: &str = "sig:other";

pub const CONTACTS: &str = "android.permission.READ_CONTACTS";
pub const WRITE_CONTACTS: &str = "android.permission.WRITE_CONTACTS";
pub const CAMERA: &str = "android.permission.CAMERA";
pub const MIC: &str = "android.permission.RECORD_AUDIO";
pub const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";
pub const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
pub const BG_LOC: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";
pub const INTERNET: &str = "android.permission.INTERNET";
pub const NOTIF: &str = "android.permission.POST_NOTIFICATIONS";
pub const READ_SMS: &str = "android.permission.READ_SMS";
pub const READ_STORAGE: &str = "android.permission.READ_EXTERNAL_STORAGE";
pub const WRITE_STORAGE: &str = "android.permission.WRITE_EXTERNAL_STORAGE";
pub const MEDIA_IMAGES: &str = "android.permission.READ_MEDIA_IMAGES";
pub const GRANT_RT: &str = "android.permission.GRANT_RUNTIME_PERMISSIONS";
pub const REVOKE_RT: &str = "android.permission.REVOKE_RUNTIME_PERMISSIONS";
pub const GET_RT: &str = "android.permission.GET_RUNTIME_PERMISSIONS";

pub const SYSTEM_UID: i32 = 1000;
pub const APP1: i32 = 10_001;
pub const APP2: i32 = 10_002;
pub const APP3: i32 = 10_003;

pub fn uid(user: i32, app: i32) -> i32 {
    user * 100_000 + app
}

pub fn sys() -> Caller {
    Caller::new(SYSTEM_UID, 1)
}

pub fn permission(name: &str, level: i32) -> PermissionInfo {
    PermissionInfo::new(name, "android", level)
}

pub fn platform_xml() -> &'static str {
    r#"<permissions>
      <permission name="android.permission.INTERNET"><group gid="inet"/></permission>
      <permission name="android.permission.READ_EXTERNAL_STORAGE" perUser="true"><group gid="sdcard_rw"/></permission>
      <assign-permission name="android.permission.MANAGE_APP_OPS_MODES" uid="shell"/>
      <assign-permission name="android.permission.UPDATE_APP_OPS_STATS" uid="media"/>
      <split-permission name="android.permission.ACCESS_FINE_LOCATION"><new-permission name="android.permission.ACCESS_COARSE_LOCATION"/></split-permission>
      <split-permission name="android.permission.WRITE_EXTERNAL_STORAGE"><new-permission name="android.permission.READ_EXTERNAL_STORAGE"/></split-permission>
      <split-permission name="android.permission.ACCESS_FINE_LOCATION" targetSdk="29"><new-permission name="android.permission.ACCESS_BACKGROUND_LOCATION"/></split-permission>
      <split-permission name="android.permission.ACCESS_COARSE_LOCATION" targetSdk="29"><new-permission name="android.permission.ACCESS_BACKGROUND_LOCATION"/></split-permission>
      <split-permission name="android.permission.READ_CONTACTS" targetSdk="16"><new-permission name="android.permission.READ_CALL_LOG"/></split-permission>
      <split-permission name="android.permission.READ_EXTERNAL_STORAGE" targetSdk="33"><new-permission name="android.permission.READ_MEDIA_IMAGES"/></split-permission>
      <split-permission name="android.permission.BODY_SENSORS" targetSdk="33"><new-permission name="android.permission.BODY_SENSORS_BACKGROUND"/></split-permission>
      <privapp-permissions package="com.sys.priv"><permission name="android.permission.INSTALL_PACKAGES"/><deny-permission name="android.permission.NET_ADMIN"/></privapp-permissions>
      <privapp-permissions package="com.permctl"><permission name="android.permission.WHITELIST_RESTRICTED_PERMISSIONS"/><permission name="android.permission.INTERACT_ACROSS_USERS"/></privapp-permissions>
      <privapp-permissions package="com.exempt"><permission name="android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS"/></privapp-permissions>
      <privapp-permissions package="com.sys.vendorpriv"><permission name="android.permission.VPRIV"/></privapp-permissions>
      <oem-permissions package="com.oem.app"><permission name="android.permission.OEMP"/></oem-permissions>
      <signature-permissions package="com.vendor.sigapp"><permission name="android.permission.SIGNATURE_ONLY"/></signature-permissions>
    </permissions>"#
}

/// The platform's own declarations (a curated subset of framework-res's manifest).
pub fn platform_declarations() -> Vec<PermissionInfo> {
    let rt = |n: &str, g: &str| {
        let mut p = permission(n, PROTECTION_DANGEROUS);
        p.group = Some(g.into());
        p
    };
    let mut fine = rt(FINE, "android.permission-group.LOCATION");
    fine.background_permission = Some(BG_LOC.into());
    let mut coarse = rt(COARSE, "android.permission-group.LOCATION");
    coarse.background_permission = Some(BG_LOC.into());
    let mut sms = rt(READ_SMS, "android.permission-group.SMS");
    sms.flags = FLAG_HARD_RESTRICTED;
    let mut rstorage = rt(READ_STORAGE, "android.permission-group.UNDEFINED");
    rstorage.flags = FLAG_SOFT_RESTRICTED;
    let mut wstorage = rt(WRITE_STORAGE, "android.permission-group.UNDEFINED");
    wstorage.flags = FLAG_SOFT_RESTRICTED;
    let sigpriv = PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED;
    vec![
        permission(INTERNET, PROTECTION_NORMAL),
        permission("android.permission.VIBRATE", PROTECTION_NORMAL),
        permission("android.permission.WAKE_LOCK", PROTECTION_NORMAL),
        rt(CONTACTS, "android.permission-group.CONTACTS"),
        rt(WRITE_CONTACTS, "android.permission-group.CONTACTS"),
        rt(
            "android.permission.READ_CALL_LOG",
            "android.permission-group.CALL_LOG",
        ),
        rt(CAMERA, "android.permission-group.CAMERA"),
        rt(MIC, "android.permission-group.MICROPHONE"),
        fine,
        coarse,
        rt(BG_LOC, "android.permission-group.UNDEFINED"),
        rt(NOTIF, "android.permission-group.NOTIFICATIONS"),
        rt(MEDIA_IMAGES, "android.permission-group.READ_MEDIA_VISUAL"),
        rt(
            "android.permission.READ_MEDIA_VISUAL_USER_SELECTED",
            "android.permission-group.READ_MEDIA_VISUAL",
        ),
        rt(
            "android.permission.ACCESS_MEDIA_LOCATION",
            "android.permission-group.UNDEFINED",
        ),
        rt(
            "android.permission.BODY_SENSORS",
            "android.permission-group.SENSORS",
        ),
        rt(
            "android.permission.BODY_SENSORS_BACKGROUND",
            "android.permission-group.UNDEFINED",
        ),
        rt(
            "android.permission.BLUETOOTH_CONNECT",
            "android.permission-group.NEARBY_DEVICES",
        ),
        sms,
        rstorage,
        wstorage,
        // signature family
        permission("android.permission.INSTALL_PACKAGES", sigpriv),
        permission("android.permission.NET_ADMIN", sigpriv),
        permission("android.permission.SIGNATURE_ONLY", PROTECTION_SIGNATURE),
        permission(
            "android.permission.SIGP",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.VPRIV",
            sigpriv | PROTECTION_FLAG_VENDOR_PRIVILEGED,
        ),
        permission(
            "android.permission.OEMP",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_OEM,
        ),
        permission(
            "android.permission.LEGACY_SIG_OR_SYSTEM",
            PROTECTION_SIGNATURE_OR_SYSTEM,
        ),
        permission(
            "android.permission.PRE23",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRE23,
        ),
        permission(
            "android.permission.INSTALLER_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER,
        ),
        permission(
            "android.permission.VERIFIER_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            "android.permission.SETUP_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_SETUP,
        ),
        permission(
            "android.permission.PREINSTALLED_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PREINSTALLED,
        ),
        permission(
            "android.permission.MODULE_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_MODULE,
        ),
        permission(
            "android.permission.COMPANION_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_COMPANION,
        ),
        permission(
            "android.permission.MANAGE_DOCUMENTS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_ROLE,
        ),
        permission(
            "android.permission.DEV_PERM",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_DEVELOPMENT,
        ),
        permission(
            "android.permission.ROLE_PERM",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_ROLE,
        ),
        permission(
            "android.permission.SYSTEM_ALERT_WINDOW",
            PROTECTION_SIGNATURE
                | PROTECTION_FLAG_APPOP
                | PROTECTION_FLAG_PRE23
                | PROTECTION_FLAG_DEVELOPMENT,
        ),
        permission(
            "android.permission.WRITE_SETTINGS",
            PROTECTION_SIGNATURE
                | PROTECTION_FLAG_APPOP
                | PROTECTION_FLAG_PRE23
                | PROTECTION_FLAG_PREINSTALLED,
        ),
        permission(
            "android.permission.INTERNAL_ONLY",
            PROTECTION_INTERNAL | PROTECTION_FLAG_PRIVILEGED,
        ),
        // permissions the callers of the service itself need
        permission(
            GRANT_RT,
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            REVOKE_RT,
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            GET_RT,
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY",
            PROTECTION_SIGNATURE,
        ),
        permission(
            "android.permission.WHITELIST_RESTRICTED_PERMISSIONS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.INTERACT_ACROSS_USERS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.INTERACT_ACROSS_USERS_FULL",
            PROTECTION_SIGNATURE,
        ),
        permission(
            "android.permission.MANAGE_APP_OPS_MODES",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission("android.permission.MANAGE_APPOPS", PROTECTION_SIGNATURE),
        permission(
            "android.permission.GET_APP_OPS_STATS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.UPDATE_APP_OPS_STATS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission("android.permission.WATCH_APPOPS", PROTECTION_SIGNATURE),
        permission(
            "android.permission.MANAGE_APP_OPS_RESTRICTIONS",
            PROTECTION_SIGNATURE,
        ),
        permission(
            "android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.RENOUNCE_PERMISSIONS",
            PROTECTION_SIGNATURE,
        ),
    ]
}

pub fn platform_package() -> PackageState {
    let mut p = PackageState::new("android", SYSTEM_UID, 36)
        .system()
        .signed(PLATFORM_SIG);
    p = p.declaring(platform_declarations());
    p.permission_groups = [
        "CONTACTS",
        "CAMERA",
        "MICROPHONE",
        "LOCATION",
        "SMS",
        "NOTIFICATIONS",
        "CALL_LOG",
        "SENSORS",
    ]
    .iter()
    .map(|g| PermissionGroupInfo {
        name: format!("android.permission-group.{g}"),
        package_name: "android".into(),
        priority: 100,
        ..Default::default()
    })
    .collect();
    p
}

pub fn system_config() -> SystemConfig {
    let mut c = SystemConfig::new();
    c.read_file(
        "/system/etc/permissions/platform.xml",
        platform_xml(),
        &Partition::System,
        &ParseOptions::default(),
    )
    .unwrap();
    c
}

pub struct World {
    pub rb: Rbperm,
    pub host: FakeHost,
}

pub fn world() -> World {
    world_with(PermissionConfig::default())
}

pub fn world_with(pcfg: PermissionConfig) -> World {
    let host = FakeHost::new();
    let mut rb = Rbperm::new(system_config(), pcfg, AppOpsConfig::default(), host.arc());
    rb.add_package(platform_package());
    World { rb, host }
}

/// A normal third-party app.
pub fn app(name: &str, app_id: i32, target_sdk: i32, requested: &[&str]) -> PackageState {
    PackageState::new(name, app_id, target_sdk)
        .requesting(requested)
        .signed(APP_SIG)
}

pub fn caller_of(app_id: i32) -> Caller {
    Caller::new(uid(0, app_id), 4242)
}

impl World {
    pub fn flags(&self, app_id: i32, perm: &str) -> u32 {
        self.rb.perms.raw_flags(app_id, 0, perm)
    }
    pub fn granted(&self, pkg: &str, perm: &str) -> bool {
        self.rb.perms.check_permission(pkg, perm, 0) == 0
    }
    pub fn granted_uid(&self, app_id: i32, perm: &str) -> bool {
        self.rb.perms.check_uid_permission(uid(0, app_id), perm) == 0
    }
    /// Install a package like the package manager does: scan then "installed".
    pub fn install(&mut self, p: PackageState) {
        let n = p.package_name.clone();
        self.rb.add_package(p);
        self.rb
            .package_installed(&n, 0, &InstalledParams::default());
    }
    pub fn grant(&mut self, pkg: &str, perm: &str) {
        self.rb
            .grant_runtime_permission(sys(), pkg, perm, 0)
            .unwrap();
    }
}
