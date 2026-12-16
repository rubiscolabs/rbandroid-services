//! `SystemConfig`: Android's `/system/etc/{permissions,sysconfig}/*.xml` reader.
//!
//! Reference: `services/core/java/com/android/server/SystemConfig.java` (Android 16 QPR2). The reader is pure:
//! callers hand it file *contents* ([`SystemConfig::read_file`]) together with the [`Partition`] they came from
//! (the partition decides which elements are honoured, exactly like `readAllPermissionsFromXml()`); the filesystem
//! walk is a [`ConfigFiles`] concern of the integrator (a helper that orders the files like `readPermissions()`
//! is provided: [`order_files`]).
//!
//! Unknown elements never fail the parse: they are recorded in [`SystemConfig::warnings`] and skipped, like
//! SystemConfig's `default:` branch.

use crate::aid_table::AID_NAMES;
use crate::xml::{self, Element};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

// ---- permissionFlag bits (SystemConfig.ALLOW_*) -------------------------------------------------------------
pub const ALLOW_FEATURES: u32 = 0x001;
pub const ALLOW_LIBS: u32 = 0x002;
pub const ALLOW_PERMISSIONS: u32 = 0x004;
pub const ALLOW_APP_CONFIGS: u32 = 0x008;
pub const ALLOW_PRIVAPP_PERMISSIONS: u32 = 0x010;
pub const ALLOW_OEM_PERMISSIONS: u32 = 0x020;
pub const ALLOW_HIDDENAPI_WHITELISTING: u32 = 0x040;
pub const ALLOW_ASSOCIATIONS: u32 = 0x080;
pub const ALLOW_OVERRIDE_APP_RESTRICTIONS: u32 = 0x100;
pub const ALLOW_IMPLICIT_BROADCASTS: u32 = 0x200;
pub const ALLOW_VENDOR_APEX: u32 = 0x400;
pub const ALLOW_SIGNATURE_PERMISSIONS: u32 = 0x800;
pub const ALLOW_ALL: u32 = !0;

/// Where a config file lives. Decides the honoured elements and the per-partition privapp/signature allowlist.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Partition {
    System,
    Vendor,
    Odm,
    Oem,
    Product,
    SystemExt,
    /// An APEX module (`/apex/<module>/etc/permissions`).
    Apex(String),
}

impl Partition {
    /// Infer the partition from an absolute path such as `/vendor/etc/permissions/x.xml` (anything unknown is
    /// `System`).
    pub fn from_path(path: &str) -> Partition {
        let p = path.trim_start_matches('/');
        let mut it = p.split('/');
        match it.next() {
            Some("vendor") => Partition::Vendor,
            Some("odm") => Partition::Odm,
            Some("oem") => Partition::Oem,
            Some("product") => Partition::Product,
            Some("system_ext") => Partition::SystemExt,
            Some("apex") => Partition::Apex(it.next().unwrap_or("").to_string()),
            _ => Partition::System,
        }
    }

    /// `SystemConfig.readAllPermissionsFromXml()`: the `permissionFlag` used for each partition.
    pub fn allow_flags(&self, o: &ParseOptions) -> u32 {
        match self {
            Partition::System | Partition::SystemExt => ALLOW_ALL,
            Partition::Vendor | Partition::Odm => {
                let mut f = ALLOW_LIBS
                    | ALLOW_FEATURES
                    | ALLOW_PRIVAPP_PERMISSIONS
                    | ALLOW_SIGNATURE_PERMISSIONS
                    | ALLOW_ASSOCIATIONS
                    | ALLOW_VENDOR_APEX;
                if o.device_initial_sdk <= 27 {
                    f |= ALLOW_PERMISSIONS | ALLOW_APP_CONFIGS; // O_MR1: backward compatibility
                }
                f
            }
            Partition::Oem => {
                ALLOW_FEATURES | ALLOW_OEM_PERMISSIONS | ALLOW_ASSOCIATIONS | ALLOW_VENDOR_APEX
            }
            Partition::Product => {
                if o.device_initial_sdk <= 30 {
                    ALLOW_ALL // R
                } else {
                    ALLOW_FEATURES
                        | ALLOW_LIBS
                        | ALLOW_PERMISSIONS
                        | ALLOW_APP_CONFIGS
                        | ALLOW_PRIVAPP_PERMISSIONS
                        | ALLOW_SIGNATURE_PERMISSIONS
                        | ALLOW_HIDDENAPI_WHITELISTING
                        | ALLOW_ASSOCIATIONS
                        | ALLOW_OVERRIDE_APP_RESTRICTIONS
                        | ALLOW_IMPLICIT_BROADCASTS
                        | ALLOW_VENDOR_APEX
                }
            }
            Partition::Apex(_) => {
                ALLOW_LIBS
                    | ALLOW_FEATURES
                    | ALLOW_PRIVAPP_PERMISSIONS
                    | ALLOW_SIGNATURE_PERMISSIONS
            }
        }
    }
}

/// Environment of the parse.
#[derive(Debug, Clone)]
pub struct ParseOptions {
    /// `Build.VERSION.DEVICE_INITIAL_SDK_INT` (partition flag compatibility rules).
    pub device_initial_sdk: i32,
    /// `Build.VERSION.SDK_INT` for `min-device-sdk` / `max-device-sdk` on `<library>`.
    pub device_sdk: i32,
    /// `ActivityManager.isLowRamDeviceStatic()` (`<feature notLowRam="true">`).
    pub low_ram: bool,
    /// aconfig flag values for `android:featureFlag` on elements (`manifest_flagging` on). Undefined flags are
    /// false, so an element guarded by an undefined flag is skipped unless negated (`AconfigFlags.skip`).
    pub feature_flags: BTreeMap<String, bool>,
    /// `new File(file).exists()` for `<library file=...>`: libraries whose file is missing are ignored. The default
    /// accepts everything; the integrator plugs the real check.
    pub file_exists: fn(&str) -> bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions {
            device_initial_sdk: 36,
            device_sdk: 36,
            low_ram: false,
            feature_flags: BTreeMap::new(),
            file_exists: |_| true,
        }
    }
}

// ---- data model ---------------------------------------------------------------------------------------------

/// `SystemConfig.SharedLibraryEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedLibraryEntry {
    pub name: String,
    pub filename: String,
    pub dependencies: Vec<String>,
    pub on_bootclasspath_since: Option<String>,
    pub on_bootclasspath_before: Option<String>,
    /// Added from `public.libraries*.txt` (not from XML).
    pub is_native: bool,
}

/// `FeatureInfo` (name + version; `reqGlEsVersion` is not modelled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureInfo {
    pub name: String,
    pub version: i32,
}

/// `SystemConfig.PermissionEntry`: a `<permission name>` with its gids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionEntry {
    pub name: String,
    pub per_user: bool,
    pub gids: Vec<i32>,
}


/// aconfig values of the real image for the flags its XML files mention (`tests/real_flags.txt`).
#[cfg(test)]
pub(crate) fn real_flag(name: &str) -> bool {
    include_str!("../tests/real_flags.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(' '))
        .find(|(n, _)| *n == name)
        .is_some_and(|(_, v)| v == "true")
}

/// `PermissionManager.SplitPermissionInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitPermissionInfo {
    pub split_permission: String,
    pub new_permissions: Vec<String>,
    pub target_sdk: i32,
}

/// package -> permission -> granted (`true` = `<permission>`, `false` = `<deny-permission>`).
pub type AllowMap = BTreeMap<String, BTreeMap<String, bool>>;

/// `PermissionAllowlist`: privapp / signature / oem allowlists, kept per partition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionAllowlist {
    pub privileged_app: AllowMap,
    pub vendor_privileged_app: AllowMap,
    pub product_privileged_app: AllowMap,
    pub system_ext_privileged_app: AllowMap,
    /// apex module -> allowlist.
    pub apex_privileged_app: BTreeMap<String, AllowMap>,
    pub signature_app: AllowMap,
    pub vendor_signature_app: AllowMap,
    pub product_signature_app: AllowMap,
    pub system_ext_signature_app: AllowMap,
    pub apex_signature_app: AllowMap,
    pub oem_app: AllowMap,
}

fn state(m: &AllowMap, pkg: &str, perm: &str) -> Option<bool> {
    m.get(pkg).and_then(|p| p.get(perm)).copied()
}

impl PermissionAllowlist {
    pub fn privileged_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.privileged_app, pkg, perm)
    }
    pub fn vendor_privileged_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.vendor_privileged_app, pkg, perm)
    }
    pub fn product_privileged_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.product_privileged_app, pkg, perm)
    }
    pub fn system_ext_privileged_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.system_ext_privileged_app, pkg, perm)
    }
    pub fn apex_privileged_app_state(&self, module: &str, pkg: &str, perm: &str) -> Option<bool> {
        self.apex_privileged_app
            .get(module)
            .and_then(|m| state(m, pkg, perm))
    }
    pub fn signature_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.signature_app, pkg, perm)
    }
    pub fn vendor_signature_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.vendor_signature_app, pkg, perm)
    }
    pub fn product_signature_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.product_signature_app, pkg, perm)
    }
    pub fn system_ext_signature_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.system_ext_signature_app, pkg, perm)
    }
    pub fn apex_signature_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.apex_signature_app, pkg, perm)
    }
    pub fn oem_app_state(&self, pkg: &str, perm: &str) -> Option<bool> {
        state(&self.oem_app, pkg, perm)
    }
    /// Packages that have any privileged-app allowlist entry in *any* partition (what
    /// `AppIdPermissionPolicy` calls `privilegedPermissionAllowlistPackages`: packages of the platform that
    /// declare permissions whose grant needs an allowlist entry).
    pub fn has_privileged_entries(&self, pkg: &str) -> bool {
        self.privileged_app.contains_key(pkg)
            || self.vendor_privileged_app.contains_key(pkg)
            || self.product_privileged_app.contains_key(pkg)
            || self.system_ext_privileged_app.contains_key(pkg)
            || self
                .apex_privileged_app
                .values()
                .any(|m| m.contains_key(pkg))
    }
}

/// Everything read from the XML files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemConfig {
    /// `<group gid>` at top level: gids given to every app.
    pub global_gids: Vec<i32>,
    /// `<assign-permission name uid>`: permissions given to non-app uids (`systemPermissions`).
    pub system_permissions: BTreeMap<i32, BTreeSet<String>>,
    pub permissions: BTreeMap<String, PermissionEntry>,
    pub split_permissions: Vec<SplitPermissionInfo>,
    pub shared_libraries: BTreeMap<String, SharedLibraryEntry>,
    pub available_features: BTreeMap<String, FeatureInfo>,
    pub unavailable_features: BTreeSet<String>,
    pub permission_allowlist: PermissionAllowlist,

    pub allow_in_power_save_except_idle: BTreeSet<String>,
    pub allow_in_power_save: BTreeSet<String>,
    pub allow_in_data_usage_save: BTreeSet<String>,
    pub allow_unthrottled_location: BTreeSet<String>,
    /// package -> attribution tags (`None` tag = "null"); an empty set means every tag (`*`).
    pub allow_adas_settings: BTreeMap<String, BTreeSet<Option<String>>>,
    pub allow_ignore_location_settings: BTreeMap<String, BTreeSet<Option<String>>>,
    pub allowlist_camera_privacy: BTreeSet<String>,
    pub allow_implicit_broadcasts: BTreeSet<String>,
    pub linked_apps: BTreeSet<String>,
    pub bg_restriction_exemption: BTreeSet<String>,
    pub default_vr_components: BTreeSet<(String, String)>,
    pub hidden_api_package_whitelist: BTreeSet<String>,
    /// target package -> allowed associated packages.
    pub allowed_associations: BTreeMap<String, BTreeSet<String>>,
    pub app_data_isolation_whitelisted_apps: BTreeSet<String>,
    pub bugreport_whitelisted_packages: BTreeSet<String>,
    pub prevent_user_disable_packages: BTreeSet<String>,
    pub rollback_whitelisted_apps: BTreeSet<String>,
    pub whitelisted_staged_installers: BTreeMap<String, bool>,
    pub backup_transport_whitelist: BTreeSet<String>,
    pub disabled_until_used_preinstalled_carrier_apps: BTreeSet<String>,
    /// carrier package -> (associated package, addedInSdk or -1).
    pub disabled_until_used_carrier_associated_apps: BTreeMap<String, Vec<(String, i32)>>,
    /// package -> class -> enabled.
    pub package_component_enabled_state: BTreeMap<String, BTreeMap<String, bool>>,
    pub package_to_user_type_allowlist: BTreeMap<String, BTreeSet<String>>,
    pub package_to_user_type_denylist: BTreeMap<String, BTreeSet<String>>,
    /// namespace -> name -> package.
    pub named_actors: BTreeMap<String, BTreeMap<String, String>>,
    /// Elements SystemConfig understands but this reader only records (tag -> attribute maps), e.g.
    /// `enhanced-confirmation-trusted-package`, `initial-package-state`, `allow-package-shareduid`.
    pub other_elements: BTreeMap<String, Vec<BTreeMap<String, String>>>,
    /// (element, package) pairs whose tag list became a wildcard (`attributionTag="*"`).
    wildcard_tags: BTreeSet<(String, String)>,
    /// Non-fatal diagnostics (`Slog.w` equivalents): unknown tags, elements not allowed in the partition, missing
    /// attributes. Order = encounter order.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfigError {
    /// The file is not well-formed XML or its root is not `<permissions>`/`<config>`.
    Xml(String),
    /// `readPermission` throws `IllegalStateException("Duplicate permission definition for NAME")`.
    DuplicatePermission(String),
}
impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Xml(s) => write!(f, "{s}"),
            ConfigError::DuplicatePermission(n) => {
                write!(f, "Duplicate permission definition for {n}")
            }
        }
    }
}
impl std::error::Error for ConfigError {}

/// `Process.getUidForName` / `getGidForName`: `-1` when the name is unknown.
pub fn aid_for_name(name: &str) -> i32 {
    match AID_NAMES.binary_search_by(|(n, _)| (*n).cmp(name)) {
        Ok(i) => AID_NAMES[i].1,
        Err(_) => name.parse::<i32>().ok().filter(|v| *v >= 0).unwrap_or(-1),
    }
}

/// Order the files of one `etc/permissions` or `etc/sysconfig` directory like `SystemConfig.readPermissions()`:
/// only `*.xml`, with `etc/permissions/platform.xml` last so that it takes precedence. Input/Output: `(path,
/// contents)`.
pub fn order_files(mut files: Vec<(String, String)>) -> Vec<(String, String)> {
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let (platform, mut rest): (Vec<_>, Vec<_>) = files
        .into_iter()
        .filter(|(p, _)| p.ends_with(".xml"))
        .partition(|(p, _)| p.ends_with("etc/permissions/platform.xml"));
    rest.extend(platform);
    rest
}

impl SystemConfig {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read every file of a partition in the right order (`readPermissions` for one directory pair).
    pub fn read_files(
        &mut self,
        partition: &Partition,
        files: Vec<(String, String)>,
        opts: &ParseOptions,
    ) -> Result<(), ConfigError> {
        for (path, text) in order_files(files) {
            self.read_file(&path, &text, partition, opts)?;
        }
        Ok(())
    }

    /// `readPermissionsFromXml`: apply one file. A malformed file is *skipped* with a warning (SystemConfig logs
    /// `Got exception parsing permissions.` and goes on) except for [`ConfigError::DuplicatePermission`] which
    /// aborts like the IllegalStateException does.
    pub fn read_file(
        &mut self,
        path: &str,
        text: &str,
        partition: &Partition,
        opts: &ParseOptions,
    ) -> Result<(), ConfigError> {
        let root = match xml::parse(text) {
            Ok(r) => r,
            Err(e) => {
                self.warnings
                    .push(format!("{path}: Got exception parsing permissions: {e}"));
                return Ok(());
            }
        };
        if root.name != "permissions" && root.name != "config" {
            self.warnings.push(format!(
                "{path}: Unexpected start tag: found {}, expected 'permissions' or 'config'",
                root.name
            ));
            return Ok(());
        }
        let flags = partition.allow_flags(opts);
        let mut ctx = Ctx {
            path,
            partition,
            flags,
            opts,
        };
        for el in &root.children {
            if skip_by_feature_flag(el, opts) {
                continue;
            }
            self.element(el, &mut ctx)?;
        }
        Ok(())
    }

    fn warn(&mut self, path: &str, el: &Element, msg: &str) {
        self.warnings
            .push(format!("{path}@{}: <{}> {msg}", el.pos, el.name));
    }

    fn element(&mut self, el: &Element, c: &mut Ctx<'_>) -> Result<(), ConfigError> {
        let allow = |bit: u32| (c.flags & bit) != 0;
        let all = c.flags == ALLOW_ALL;
        let path = c.path;
        let pkg_set = |this: &mut Self,
                       allowed: bool,
                       sel: fn(&mut SystemConfig) -> &mut BTreeSet<String>| {
            if !allowed {
                this.warn(path, el, "not allowed in partition");
                return;
            }
            match el.attr("package") {
                Some(p) => {
                    sel(this).insert(p.to_string());
                }
                None => this.warn(path, el, "without package"),
            }
        };
        match el.name.as_str() {
            "group" => {
                if !all {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(g) = el.attr("gid") {
                    let gid = aid_for_name(g);
                    self.global_gids.push(gid);
                } else {
                    self.warn(path, el, "without gid");
                }
            }
            "permission" => {
                if !allow(ALLOW_PERMISSIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(name) = el.attr("name") {
                    self.read_permission(el, name, path)?;
                } else {
                    self.warn(path, el, "without name");
                }
            }
            "assign-permission" => {
                if !allow(ALLOW_PERMISSIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    match (el.attr("name"), el.attr("uid")) {
                        (Some(n), Some(u)) => {
                            let uid = aid_for_name(u);
                            if uid < 0 {
                                self.warn(path, el, &format!("unknown uid {u}"));
                            } else {
                                self.system_permissions
                                    .entry(uid)
                                    .or_default()
                                    .insert(n.to_string());
                            }
                        }
                        _ => self.warn(path, el, "without name or uid"),
                    }
                }
            }
            "split-permission" => {
                if !allow(ALLOW_PERMISSIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    self.read_split_permission(el, path);
                }
            }
            "library" | "apex-library" => {
                if !allow(ALLOW_LIBS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    self.read_library(el, c);
                }
            }
            "feature" => {
                if !allow(ALLOW_FEATURES) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(name) = el.attr("name") {
                    let version = el
                        .attr("version")
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    let allowed = !c.opts.low_ram || el.attr("notLowRam") != Some("true");
                    if allowed {
                        self.add_feature(name, version);
                    }
                } else {
                    self.warn(path, el, "without name");
                }
            }
            "unavailable-feature" => {
                if !allow(ALLOW_FEATURES) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(name) = el.attr("name") {
                    self.unavailable_features.insert(name.to_string());
                } else {
                    self.warn(path, el, "without name");
                }
            }
            "allow-in-power-save-except-idle" => {
                pkg_set(self, allow(ALLOW_OVERRIDE_APP_RESTRICTIONS), |s| {
                    &mut s.allow_in_power_save_except_idle
                })
            }
            "allow-in-power-save" => pkg_set(self, allow(ALLOW_OVERRIDE_APP_RESTRICTIONS), |s| {
                &mut s.allow_in_power_save
            }),
            "allow-in-data-usage-save" => {
                pkg_set(self, allow(ALLOW_OVERRIDE_APP_RESTRICTIONS), |s| {
                    &mut s.allow_in_data_usage_save
                })
            }
            "allow-unthrottled-location" => {
                pkg_set(self, allow(ALLOW_OVERRIDE_APP_RESTRICTIONS), |s| {
                    &mut s.allow_unthrottled_location
                })
            }
            "camera-privacy-allowlisted-app" => {
                pkg_set(self, allow(ALLOW_OVERRIDE_APP_RESTRICTIONS), |s| {
                    &mut s.allowlist_camera_privacy
                })
            }
            "bg-restriction-exemption" => {
                pkg_set(self, allow(ALLOW_OVERRIDE_APP_RESTRICTIONS), |s| {
                    &mut s.bg_restriction_exemption
                })
            }
            "allow-adas-location-settings" | "allow-ignore-location-settings" => {
                if !allow(ALLOW_OVERRIDE_APP_RESTRICTIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(pkg) = el.attr("package") {
                    let tag = el.attr("attributionTag");
                    let map = if el.name == "allow-adas-location-settings" {
                        &mut self.allow_adas_settings
                    } else {
                        &mut self.allow_ignore_location_settings
                    };
                    let tags = map.entry(pkg.to_string()).or_default();
                    // an empty set means "all tags"; once empty it stays empty (SystemConfig: `!tags.isEmpty()`)
                    let is_wild = tag == Some("*");
                    if is_wild {
                        tags.clear();
                        // mark wildcard by keeping the entry with an empty set; later specific tags are ignored
                        self.wildcard_tags
                            .insert((el.name.clone(), pkg.to_string()));
                    } else if !self
                        .wildcard_tags
                        .contains(&(el.name.clone(), pkg.to_string()))
                    {
                        let t = match tag {
                            Some("null") | None => None,
                            Some(t) => Some(t.to_string()),
                        };
                        tags.insert(t);
                    }
                } else {
                    self.warn(path, el, "without package");
                }
            }
            "allow-implicit-broadcast" => {
                if !allow(ALLOW_IMPLICIT_BROADCASTS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(a) = el.attr("action") {
                    self.allow_implicit_broadcasts.insert(a.to_string());
                } else {
                    self.warn(path, el, "without action");
                }
            }
            "app-link" => pkg_set(self, allow(ALLOW_APP_CONFIGS), |s| &mut s.linked_apps),
            "default-enabled-vr-app" => {
                if !allow(ALLOW_APP_CONFIGS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    match (el.attr("package"), el.attr("class")) {
                        (Some(p), Some(k)) => {
                            self.default_vr_components
                                .insert((p.to_string(), k.to_string()));
                        }
                        _ => self.warn(path, el, "without package or class"),
                    }
                }
            }
            "component-override" => {
                if let Some(pkg) = el.attr("package") {
                    for ch in el.children.iter().filter(|c| c.name == "component") {
                        match (ch.attr("class"), ch.attr("enabled")) {
                            (Some(cls), Some(en)) => {
                                let cls = if cls.starts_with('.') {
                                    format!("{pkg}{cls}")
                                } else {
                                    cls.to_string()
                                };
                                self.package_component_enabled_state
                                    .entry(pkg.to_string())
                                    .or_default()
                                    .insert(cls, en != "false");
                            }
                            _ => {
                                self.warn(path, ch, "without class or enabled");
                                break; // SystemConfig returns from the whole element here
                            }
                        }
                    }
                }
            }
            "backup-transport-whitelisted-service" => {
                if !allow(ALLOW_FEATURES) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(s) = el.attr("service") {
                    self.backup_transport_whitelist.insert(s.to_string());
                } else {
                    self.warn(path, el, "without service");
                }
            }
            "disabled-until-used-preinstalled-carrier-associated-app" => {
                if !allow(ALLOW_APP_CONFIGS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let (Some(p), Some(cp)) =
                    (el.attr("package"), el.attr("carrierAppPackage"))
                {
                    let sdk = match el.attr("addedInSdk") {
                        None | Some("") => -1,
                        Some(s) => match s.parse() {
                            Ok(v) => v,
                            Err(_) => return Ok(()),
                        },
                    };
                    self.disabled_until_used_carrier_associated_apps
                        .entry(cp.to_string())
                        .or_default()
                        .push((p.to_string(), sdk));
                } else {
                    self.warn(path, el, "without package or carrierAppPackage");
                }
            }
            "disabled-in-sku" | "disabled-until-used-preinstalled-carrier-app" => {
                pkg_set(self, allow(ALLOW_APP_CONFIGS), |s| {
                    &mut s.disabled_until_used_preinstalled_carrier_apps
                })
            }
            "enabled-in-sku-override" => {
                if !allow(ALLOW_APP_CONFIGS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(p) = el.attr("package") {
                    if !self.disabled_until_used_preinstalled_carrier_apps.remove(p) {
                        self.warn(
                            path,
                            el,
                            &format!("packagename:{p} not included in disabled-in-sku"),
                        );
                    }
                }
            }
            "privapp-permissions" => {
                if !allow(ALLOW_PRIVAPP_PERMISSIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    let a = &mut self.permission_allowlist;
                    let map = match c.partition {
                        Partition::Vendor | Partition::Odm => &mut a.vendor_privileged_app,
                        Partition::Product => &mut a.product_privileged_app,
                        Partition::SystemExt => &mut a.system_ext_privileged_app,
                        Partition::Apex(m) => a.apex_privileged_app.entry(m.clone()).or_default(),
                        _ => &mut a.privileged_app,
                    };
                    read_allowlist(el, map);
                }
            }
            "signature-permissions" => {
                if !allow(ALLOW_SIGNATURE_PERMISSIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    let a = &mut self.permission_allowlist;
                    let map = match c.partition {
                        Partition::Vendor | Partition::Odm => &mut a.vendor_signature_app,
                        Partition::Product => &mut a.product_signature_app,
                        Partition::SystemExt => &mut a.system_ext_signature_app,
                        Partition::Apex(_) => &mut a.apex_signature_app,
                        _ => &mut a.signature_app,
                    };
                    read_allowlist(el, map);
                }
            }
            "oem-permissions" => {
                if !allow(ALLOW_OEM_PERMISSIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else {
                    read_allowlist(el, &mut self.permission_allowlist.oem_app);
                }
            }
            "hidden-api-whitelisted-app" => {
                pkg_set(self, allow(ALLOW_HIDDENAPI_WHITELISTING), |s| {
                    &mut s.hidden_api_package_whitelist
                })
            }
            "allow-association" => {
                if !allow(ALLOW_ASSOCIATIONS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let (Some(t), Some(a)) = (el.attr("target"), el.attr("allowed")) {
                    self.allowed_associations
                        .entry(t.to_string())
                        .or_default()
                        .insert(a.to_string());
                }
            }
            "app-data-isolation-whitelisted-app" => {
                pkg_set(self, true, |s| &mut s.app_data_isolation_whitelisted_apps)
            }
            "bugreport-whitelisted" => {
                pkg_set(self, true, |s| &mut s.bugreport_whitelisted_packages)
            }
            "prevent-disable" => pkg_set(self, true, |s| &mut s.prevent_user_disable_packages),
            "rollback-whitelisted-app" => pkg_set(self, true, |s| &mut s.rollback_whitelisted_apps),
            "whitelisted-staged-installer" => {
                if !allow(ALLOW_APP_CONFIGS) {
                    self.warn(path, el, "not allowed in partition");
                } else if let Some(p) = el.attr("package") {
                    let modules = el.attr("isModulesInstaller") == Some("true");
                    self.whitelisted_staged_installers
                        .insert(p.to_string(), modules);
                } else {
                    self.warn(path, el, "without package");
                }
            }
            "install-in-user-type" => {
                if let Some(p) = el.attr("package").filter(|p| !p.is_empty()) {
                    for ch in &el.children {
                        let ut = ch.attr("user-type").filter(|u| !u.is_empty());
                        match (ch.name.as_str(), ut) {
                            ("install-in", Some(u)) => {
                                self.package_to_user_type_allowlist
                                    .entry(p.to_string())
                                    .or_default()
                                    .insert(u.to_string());
                            }
                            ("do-not-install-in", Some(u)) => {
                                self.package_to_user_type_denylist
                                    .entry(p.to_string())
                                    .or_default()
                                    .insert(u.to_string());
                            }
                            ("install-in" | "do-not-install-in", None) => {}
                            _ => self.warn(path, ch, "unknown element in <install-in-user-type>"),
                        }
                    }
                }
            }
            "named-actor" => match (el.attr("namespace"), el.attr("name"), el.attr("package")) {
                (Some(ns), Some(n), Some(p))
                    if !ns.is_empty() && !n.is_empty() && !p.is_empty() =>
                {
                    self.named_actors
                        .entry(ns.to_string())
                        .or_default()
                        .insert(n.to_string(), p.to_string());
                }
                _ => self.warn(path, el, "missing namespace, name or package"),
            },
            // understood by SystemConfig but irrelevant for permissions: recorded only
            "overlay-config-signature"
            | "allowed-vendor-apex"
            | "install-constraints-allowed"
            | "update-ownership"
            | "initial-package-state"
            | "allow-package-shareduid"
            | "asl-file"
            | "require-strict-signature"
            | "oem-defined-uid"
            | "enhanced-confirmation-trusted-package"
            | "enhanced-confirmation-trusted-installer" => {
                let m: BTreeMap<String, String> = el.attrs.iter().cloned().collect();
                self.other_elements
                    .entry(el.name.clone())
                    .or_default()
                    .push(m);
            }
            other => self
                .warnings
                .push(format!("{path}@{}: Tag {other} is unknown", el.pos)),
        }
        Ok(())
    }

    fn read_permission(&mut self, el: &Element, name: &str, path: &str) -> Result<(), ConfigError> {
        if self.permissions.contains_key(name) {
            return Err(ConfigError::DuplicatePermission(name.to_string()));
        }
        let per_user = el.attr("perUser") == Some("true");
        let mut entry = PermissionEntry {
            name: name.to_string(),
            per_user,
            gids: vec![],
        };
        for ch in el.children.iter().filter(|c| c.name == "group") {
            match ch.attr("gid") {
                Some(g) => {
                    let gid = aid_for_name(g);
                    if gid != -1 {
                        entry.gids.push(gid);
                    } else {
                        self.warn(
                            path,
                            ch,
                            &format!("Unknown group {g} for permission {name}"),
                        );
                    }
                }
                None => self.warn(path, ch, &format!("without gid for permission {name}")),
            }
        }
        self.permissions.insert(name.to_string(), entry);
        Ok(())
    }

    fn read_split_permission(&mut self, el: &Element, path: &str) {
        let Some(split) = el.attr("name") else {
            self.warn(path, el, "without name");
            return;
        };
        let target_sdk = match el.attr("targetSdk") {
            None | Some("") => CUR_DEVELOPMENT + 1,
            Some(s) => match s.parse() {
                Ok(v) => v,
                Err(_) => {
                    self.warn(path, el, "targetSdk not an integer");
                    return;
                }
            },
        };
        let new_permissions: Vec<String> = el
            .children
            .iter()
            .filter(|c| c.name == "new-permission")
            .filter_map(|c| c.attr("name").filter(|n| !n.is_empty()).map(str::to_string))
            .collect();
        if !new_permissions.is_empty() {
            self.split_permissions.push(SplitPermissionInfo {
                split_permission: split.to_string(),
                new_permissions,
                target_sdk,
            });
        }
    }

    fn read_library(&mut self, el: &Element, c: &Ctx<'_>) {
        let path = c.path;
        let (Some(name), Some(file)) = (el.attr("name"), el.attr("file")) else {
            self.warn(path, el, "without name or file");
            return;
        };
        let sdk_ok = |v: Option<&str>, at_least: bool| -> bool {
            match v.and_then(|s| s.trim().parse::<i32>().ok()) {
                None => true, // absent or codename: accepted (UNVERIFIED for codenames)
                Some(n) => {
                    if at_least {
                        c.opts.device_sdk >= n
                    } else {
                        c.opts.device_sdk <= n
                    }
                }
            }
        };
        let min_ok = sdk_ok(el.attr("min-device-sdk"), true);
        let max_ok = sdk_ok(el.attr("max-device-sdk"), false);
        let exists = (c.opts.file_exists)(file);
        if min_ok && max_ok && exists {
            self.shared_libraries.insert(
                name.to_string(),
                SharedLibraryEntry {
                    name: name.to_string(),
                    filename: file.to_string(),
                    dependencies: el
                        .attr("dependency")
                        .map(|d| d.split(':').map(str::to_string).collect())
                        .unwrap_or_default(),
                    on_bootclasspath_since: el.attr("on-bootclasspath-since").map(str::to_string),
                    on_bootclasspath_before: el.attr("on-bootclasspath-before").map(str::to_string),
                    is_native: false,
                },
            );
        } else {
            self.warnings.push(format!("{path}: Ignore shared library {name} (min_ok={min_ok} max_ok={max_ok} exists={exists})"));
        }
    }

    /// `SystemConfig.addFeature`: the highest version wins.
    pub fn add_feature(&mut self, name: &str, version: i32) {
        self.available_features
            .entry(name.to_string())
            .and_modify(|f| f.version = f.version.max(version))
            .or_insert(FeatureInfo {
                name: name.to_string(),
                version,
            });
    }

    /// `SystemConfig.removeFeature`.
    pub fn remove_feature(&mut self, name: &str) -> bool {
        self.available_features.remove(name).is_some()
    }

    /// End of `readAllPermissions()`: apply `<unavailable-feature>` removals (they need every file to have been
    /// read first) and the environment-derived features. Idempotent.
    pub fn finalize(&mut self, env: &EnvFeatures) {
        let unavailable: Vec<String> = self.unavailable_features.iter().cloned().collect();
        self.add_environment_features(env);
        for f in unavailable {
            self.remove_feature(&f);
        }
    }

    /// `readAllPermissionsFromEnvironment`: features that depend on the device rather than on files.
    pub fn add_environment_features(&mut self, env: &EnvFeatures) {
        self.add_feature(
            if env.low_ram {
                "android.hardware.ram.low"
            } else {
                "android.hardware.ram.normal"
            },
            0,
        );
        if env.incremental_version > 0 {
            self.add_feature(
                "android.software.incremental_delivery",
                env.incremental_version,
            );
        }
        // PackageManager.APP_ENUMERATION_ENABLED_BY_DEFAULT == true
        self.add_feature("android.software.app_enumeration", 0);
        if env.device_initial_sdk >= 29 {
            self.add_feature("android.software.ipsec_tunnels", 0);
        }
        if env.vsr_api_level > 33 {
            self.add_feature("android.software.ipsec_tunnel_migration", 0);
        }
        if let Some((maj, min)) = env.kernel_version_if_erofs {
            if (maj, min) >= (5, 10) {
                self.add_feature("android.software.erofs", 0);
            } else if (maj, min) >= (4, 19) {
                self.add_feature("android.software.erofs_legacy", 0);
            }
        }
    }

    /// `readPublicLibrariesListFile`: `public.libraries*.txt` (one `soname [options]` per line, `#` comments) adds
    /// native shared libraries (`is_native`).
    pub fn add_public_native_libraries(&mut self, text: &str) {
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let soname = line.trim().split(' ').next().unwrap_or("");
            if soname.is_empty() {
                continue;
            }
            self.shared_libraries.insert(
                soname.to_string(),
                SharedLibraryEntry {
                    name: soname.to_string(),
                    filename: soname.to_string(),
                    dependencies: vec![],
                    on_bootclasspath_since: None,
                    on_bootclasspath_before: None,
                    is_native: true,
                },
            );
        }
    }

    // ---- registry API (hasSystemFeature, libraries) -------------------------------------------------------

    /// `PackageManager.hasSystemFeature(name, version)`: available with a version at least `version`.
    pub fn has_system_feature(&self, name: &str, version: i32) -> bool {
        self.available_features
            .get(name)
            .is_some_and(|f| f.version >= version)
    }

    /// `PackageManager.getSystemAvailableFeatures()` (sorted by name).
    pub fn system_available_features(&self) -> Vec<FeatureInfo> {
        self.available_features.values().cloned().collect()
    }

    /// `PackageManager.getSystemSharedLibraryNames()`.
    pub fn shared_library_names(&self) -> Vec<String> {
        self.shared_libraries.keys().cloned().collect()
    }

    pub fn shared_library(&self, name: &str) -> Option<&SharedLibraryEntry> {
        self.shared_libraries.get(name)
    }

    /// Libraries ordered so that dependencies come before their dependents (stable among independent ones,
    /// unknown dependencies ignored, cycles broken by name order).
    pub fn libraries_in_dependency_order(&self) -> Vec<&SharedLibraryEntry> {
        fn visit<'a>(
            cfg: &'a SystemConfig,
            n: &str,
            done: &mut BTreeSet<String>,
            stack: &mut BTreeSet<String>,
            out: &mut Vec<&'a SharedLibraryEntry>,
        ) {
            if done.contains(n) || stack.contains(n) {
                return;
            }
            let Some(e) = cfg.shared_libraries.get(n) else {
                return;
            };
            stack.insert(n.to_string());
            for d in &e.dependencies {
                visit(cfg, d, done, stack, out);
            }
            stack.remove(n);
            done.insert(n.to_string());
            out.push(e);
        }
        let mut out = Vec::new();
        let (mut done, mut stack) = (BTreeSet::new(), BTreeSet::new());
        for n in self.shared_libraries.keys() {
            visit(self, n, &mut done, &mut stack, &mut out);
        }
        out
    }

    /// gids of `<permission name>`, resolved for a user (`Permission.getGidsForUser`).
    pub fn permission_gids(&self, name: &str, user_id: i32) -> Vec<i32> {
        match self.permissions.get(name) {
            None => vec![],
            Some(p) if p.per_user => p
                .gids
                .iter()
                .map(|g| crate::uid::get_uid(user_id, *g))
                .collect(),
            Some(p) => p.gids.clone(),
        }
    }

    /// Permissions of a non-app uid (`assign-permission`), e.g. `uid 1000`.
    pub fn system_uid_permissions(&self, uid: i32) -> Option<&BTreeSet<String>> {
        self.system_permissions.get(&uid)
    }
}

/// Inputs of [`SystemConfig::add_environment_features`].
#[derive(Debug, Clone, Default)]
pub struct EnvFeatures {
    pub low_ram: bool,
    pub incremental_version: i32,
    pub device_initial_sdk: i32,
    pub vsr_api_level: i32,
    /// `Some((major, minor))` of the kernel when `/sys/fs/erofs` exists.
    pub kernel_version_if_erofs: Option<(u32, u32)>,
}

/// `Build.VERSION_CODES.CUR_DEVELOPMENT`.
pub const CUR_DEVELOPMENT: i32 = 10000;

struct Ctx<'a> {
    path: &'a str,
    partition: &'a Partition,
    flags: u32,
    opts: &'a ParseOptions,
}

/// `AconfigFlags.skipCurrentElement(null, parser, allowNoNamespace=true)`.
fn skip_by_feature_flag(el: &Element, opts: &ParseOptions) -> bool {
    let Some(f) = el.attr_prefixed("featureFlag") else {
        return false;
    };
    let f = f.trim();
    let (negated, name) = match f.strip_prefix('!') {
        Some(n) => (true, n.trim()),
        None => (false, f),
    };
    let value = opts.feature_flags.get(name).copied().unwrap_or(false);
    value == negated
}

/// `readPermissionAllowlist`.
fn read_allowlist(el: &Element, allowlist: &mut AllowMap) {
    let Some(pkg) = el.attr("package").filter(|p| !p.is_empty()) else {
        return;
    };
    let perms = allowlist.entry(pkg.to_string()).or_default();
    for ch in &el.children {
        let Some(n) = ch.attr("name").filter(|n| !n.is_empty()) else {
            continue;
        };
        match ch.name.as_str() {
            "permission" => {
                perms.insert(n.to_string(), true);
            }
            "deny-permission" => {
                perms.insert(n.to_string(), false);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(files: &[(&str, &str)]) -> SystemConfig {
        let mut c = SystemConfig::new();
        let o = ParseOptions::default();
        for (p, t) in files {
            c.read_file(p, t, &Partition::from_path(p), &o).unwrap();
        }
        c
    }

    #[test]
    fn platform_xml_style_permissions_groups_and_assign() {
        let c = cfg(&[(
            "/system/etc/permissions/platform.xml",
            r#"<?xml version="1.0"?><permissions>
              <permission name="android.permission.INTERNET"><group gid="inet"/></permission>
              <permission name="android.permission.READ_EXTERNAL_STORAGE" perUser="true"><group gid="sdcard_rw"/><group gid="nonexistent_gid"/></permission>
              <assign-permission name="android.permission.MODIFY_AUDIO_SETTINGS" uid="media"/>
              <assign-permission name="android.permission.X" uid="nosuchuid"/>
              <group gid="log"/>
            </permissions>"#,
        )]);
        assert_eq!(
            c.permissions["android.permission.INTERNET"].gids,
            vec![3003]
        );
        assert_eq!(
            c.permission_gids("android.permission.INTERNET", 10),
            vec![3003]
        );
        let p = &c.permissions["android.permission.READ_EXTERNAL_STORAGE"];
        assert!(p.per_user);
        assert_eq!(p.gids, vec![1015]);
        // per-user gids are mapped into the user's range
        assert_eq!(
            c.permission_gids("android.permission.READ_EXTERNAL_STORAGE", 10),
            vec![10 * 100000 + 1015]
        );
        assert_eq!(c.global_gids, vec![1007]);
        assert!(c.system_permissions[&1013].contains("android.permission.MODIFY_AUDIO_SETTINGS"));
        assert!(c.warnings.iter().any(|w| w.contains("nonexistent_gid")));
        assert!(c.warnings.iter().any(|w| w.contains("unknown uid")));
    }

    #[test]
    fn duplicate_permission_is_an_error() {
        let mut c = SystemConfig::new();
        let o = ParseOptions::default();
        let x = r#"<permissions><permission name="a.B"/><permission name="a.B"/></permissions>"#;
        let e = c
            .read_file("/system/etc/permissions/x.xml", x, &Partition::System, &o)
            .unwrap_err();
        assert_eq!(e, ConfigError::DuplicatePermission("a.B".into()));
    }

    #[test]
    fn split_permissions_and_default_target_sdk() {
        let c = cfg(&[(
            "/system/etc/permissions/platform.xml",
            r#"<permissions>
              <split-permission name="android.permission.ACCESS_COARSE_LOCATION" targetSdk="30">
                <new-permission name="android.permission.ACCESS_BACKGROUND_LOCATION"/>
              </split-permission>
              <split-permission name="p.NoTarget"><new-permission name="p.New"/></split-permission>
              <split-permission name="p.Empty" targetSdk="10"/>
              <split-permission name="p.Bad" targetSdk="x"><new-permission name="p.New"/></split-permission>
            </permissions>"#,
        )]);
        assert_eq!(c.split_permissions.len(), 2);
        assert_eq!(c.split_permissions[0].target_sdk, 30);
        assert_eq!(c.split_permissions[1].target_sdk, CUR_DEVELOPMENT + 1);
    }

    #[test]
    fn libraries_features_and_unavailable_feature() {
        let mut c = cfg(&[(
            "/system/etc/permissions/a.xml",
            r#"<permissions>
              <library name="android.test.base" file="/system/framework/android.test.base.jar" dependency="a:b"/>
              <library name="old" file="/f.jar" max-device-sdk="20"/>
              <library name="new" file="/f.jar" min-device-sdk="99"/>
              <library name="nofile"/>
              <feature name="android.hardware.touchscreen"/>
              <feature name="android.hardware.touchscreen" version="3"/>
              <feature name="android.hardware.touchscreen" version="2"/>
              <unavailable-feature name="android.hardware.wifi"/>
              <feature name="android.hardware.wifi"/>
            </permissions>"#,
        )]);
        assert_eq!(c.shared_libraries.len(), 1);
        assert_eq!(
            c.shared_library("android.test.base").unwrap().dependencies,
            vec!["a", "b"]
        );
        assert!(c.has_system_feature("android.hardware.touchscreen", 3));
        assert!(!c.has_system_feature("android.hardware.touchscreen", 4));
        assert!(c.has_system_feature("android.hardware.wifi", 0));
        c.finalize(&EnvFeatures {
            low_ram: false,
            device_initial_sdk: 36,
            vsr_api_level: 36,
            ..Default::default()
        });
        assert!(!c.has_system_feature("android.hardware.wifi", 0));
        assert!(c.has_system_feature("android.hardware.ram.normal", 0));
        assert!(c.has_system_feature("android.software.ipsec_tunnels", 0));
        assert!(c.has_system_feature("android.software.app_enumeration", 0));
        c.finalize(&EnvFeatures::default()); // idempotent
        assert!(!c.has_system_feature("android.hardware.wifi", 0));
    }

    #[test]
    fn low_ram_not_low_ram_feature() {
        let mut c = SystemConfig::new();
        let o = ParseOptions {
            low_ram: true,
            ..Default::default()
        };
        c.read_file(
            "/system/etc/permissions/a.xml",
            r#"<config><feature name="f.a" notLowRam="true"/><feature name="f.b"/></config>"#,
            &Partition::System,
            &o,
        )
        .unwrap();
        assert!(!c.has_system_feature("f.a", 0));
        assert!(c.has_system_feature("f.b", 0));
    }

    #[test]
    fn privapp_signature_oem_allowlists_per_partition() {
        let sys = r#"<permissions><privapp-permissions package="com.sys"><permission name="p.A"/><deny-permission name="p.B"/></privapp-permissions>
            <privapp-permissions package="com.sys"><permission name="p.C"/></privapp-permissions>
            <signature-permissions package="com.sig"><permission name="s.A"/></signature-permissions></permissions>"#;
        let vendor = r#"<permissions><privapp-permissions package="com.v"><permission name="p.V"/></privapp-permissions>
            <oem-permissions package="com.oem"><permission name="o.A"/></oem-permissions></permissions>"#;
        let pe = r#"<permissions><privapp-permissions package="com.pe"><permission name="p.E"/></privapp-permissions></permissions>"#;
        let apex = r#"<permissions><privapp-permissions package="com.ap"><permission name="p.X"/></privapp-permissions></permissions>"#;
        let c = cfg(&[
            ("/system/etc/permissions/p.xml", sys),
            ("/vendor/etc/permissions/p.xml", vendor),
            ("/system_ext/etc/permissions/p.xml", pe),
            ("/apex/com.android.foo/etc/permissions/p.xml", apex),
        ]);
        let a = &c.permission_allowlist;
        assert_eq!(a.privileged_app_state("com.sys", "p.A"), Some(true));
        assert_eq!(a.privileged_app_state("com.sys", "p.B"), Some(false));
        assert_eq!(
            a.privileged_app_state("com.sys", "p.C"),
            Some(true),
            "same package merges"
        );
        assert_eq!(a.privileged_app_state("com.sys", "p.Z"), None);
        assert_eq!(a.signature_app_state("com.sig", "s.A"), Some(true));
        assert_eq!(a.vendor_privileged_app_state("com.v", "p.V"), Some(true));
        assert_eq!(
            a.privileged_app_state("com.v", "p.V"),
            None,
            "vendor entries stay in the vendor list"
        );
        assert_eq!(
            a.system_ext_privileged_app_state("com.pe", "p.E"),
            Some(true)
        );
        assert_eq!(
            a.apex_privileged_app_state("com.android.foo", "com.ap", "p.X"),
            Some(true)
        );
        // vendor is not allowed to define OEM permissions (only the oem partition is)
        assert_eq!(a.oem_app_state("com.oem", "o.A"), None);
        assert!(
            c.warnings
                .iter()
                .any(|w| w.contains("oem-permissions") && w.contains("not allowed"))
        );
    }

    #[test]
    fn vendor_partition_cannot_define_permissions() {
        let c = cfg(&[(
            "/vendor/etc/permissions/x.xml",
            r#"<permissions><permission name="v.P"/><assign-permission name="v.Q" uid="system"/>
               <feature name="v.f"/><library name="l" file="/vendor/lib.jar"/>
               <allow-in-power-save package="p"/><hidden-api-whitelisted-app package="p"/></permissions>"#,
        )]);
        assert!(c.permissions.is_empty());
        assert!(c.system_permissions.is_empty());
        assert!(c.has_system_feature("v.f", 0));
        assert!(c.shared_library("l").is_some());
        assert!(c.allow_in_power_save.is_empty());
        assert!(c.hidden_api_package_whitelist.is_empty());
        // ... unless the device launched before O_MR1 (backward compatibility)
        let mut c2 = SystemConfig::new();
        let o = ParseOptions {
            device_initial_sdk: 26,
            ..Default::default()
        };
        c2.read_file(
            "/vendor/etc/permissions/x.xml",
            r#"<permissions><permission name="v.P"/></permissions>"#,
            &Partition::Vendor,
            &o,
        )
        .unwrap();
        assert!(c2.permissions.contains_key("v.P"));
    }

    #[test]
    fn app_config_elements() {
        let c = cfg(&[(
            "/system/etc/sysconfig/x.xml",
            r#"<config>
              <allow-in-power-save-except-idle package="a"/><allow-in-power-save package="b"/>
              <allow-in-data-usage-save package="c"/><allow-unthrottled-location package="d"/>
              <allow-implicit-broadcast action="android.intent.action.X"/>
              <app-link package="e"/><default-enabled-vr-app package="f" class="f.C"/>
              <hidden-api-whitelisted-app package="g"/>
              <allow-association target="h" allowed="i"/><allow-association target="h" allowed="j"/>
              <bg-restriction-exemption package="k"/><bugreport-whitelisted package="l"/>
              <prevent-disable package="m"/><app-data-isolation-whitelisted-app package="n"/>
              <rollback-whitelisted-app package="o"/>
              <whitelisted-staged-installer package="q" isModulesInstaller="true"/>
              <camera-privacy-allowlisted-app package="r"/>
              <allow-ignore-location-settings package="s" attributionTag="t1"/>
              <allow-ignore-location-settings package="s" attributionTag="null"/>
              <allow-adas-location-settings package="u" attributionTag="*"/>
              <allow-adas-location-settings package="u" attributionTag="late"/>
              <component-override package="v"><component class=".Act" enabled="false"/><component class="w.Svc" enabled="true"/></component-override>
              <install-in-user-type package="x"><install-in user-type="FULL"/><do-not-install-in user-type="PROFILE"/></install-in-user-type>
              <named-actor namespace="ns" name="nm" package="pk"/>
              <disabled-in-sku package="y"/><enabled-in-sku-override package="y"/>
              <disabled-until-used-preinstalled-carrier-associated-app package="z" carrierAppPackage="cz" addedInSdk="30"/>
              <backup-transport-whitelisted-service service="a.b/.C"/>
              <initial-package-state package="ps" stopped="true"/>
              <totally-unknown-tag foo="bar"><nested/></totally-unknown-tag>
            </config>"#,
        )]);
        assert!(
            c.allow_in_power_save_except_idle.contains("a") && c.allow_in_power_save.contains("b")
        );
        assert!(
            c.allow_in_data_usage_save.contains("c") && c.allow_unthrottled_location.contains("d")
        );
        assert!(
            c.allow_implicit_broadcasts
                .contains("android.intent.action.X")
        );
        assert!(c.linked_apps.contains("e"));
        assert!(
            c.default_vr_components
                .contains(&("f".into(), "f.C".into()))
        );
        assert!(c.hidden_api_package_whitelist.contains("g"));
        assert_eq!(c.allowed_associations["h"].len(), 2);
        assert!(
            c.bg_restriction_exemption.contains("k")
                && c.bugreport_whitelisted_packages.contains("l")
        );
        assert!(
            c.prevent_user_disable_packages.contains("m")
                && c.app_data_isolation_whitelisted_apps.contains("n")
        );
        assert!(c.rollback_whitelisted_apps.contains("o"));
        assert_eq!(c.whitelisted_staged_installers["q"], true);
        assert!(c.allowlist_camera_privacy.contains("r"));
        assert_eq!(c.allow_ignore_location_settings["s"].len(), 2);
        assert!(c.allow_ignore_location_settings["s"].contains(&None));
        assert!(
            c.allow_adas_settings["u"].is_empty(),
            "wildcard wins and later tags are ignored"
        );
        assert_eq!(
            c.package_component_enabled_state["v"][&"v.Act".to_string()],
            false
        );
        assert_eq!(c.package_component_enabled_state["v"]["w.Svc"], true);
        assert!(c.package_to_user_type_allowlist["x"].contains("FULL"));
        assert!(c.package_to_user_type_denylist["x"].contains("PROFILE"));
        assert_eq!(c.named_actors["ns"]["nm"], "pk");
        assert!(
            c.disabled_until_used_preinstalled_carrier_apps.is_empty(),
            "override removed it"
        );
        assert_eq!(
            c.disabled_until_used_carrier_associated_apps["cz"],
            vec![("z".to_string(), 30)]
        );
        assert!(c.backup_transport_whitelist.contains("a.b/.C"));
        assert_eq!(
            c.other_elements["initial-package-state"][0]["stopped"],
            "true"
        );
        assert!(c.warnings.iter().any(|w| w.contains("totally-unknown-tag")));
    }

    #[test]
    fn feature_flag_guarded_elements() {
        let xml = r#"<permissions>
            <permission name="on.P" android:featureFlag="my.flag"/>
            <permission name="off.P" android:featureFlag="!my.flag"/>
            <permission name="undef.P" android:featureFlag="other.flag"/>
            <permission name="undef.neg.P" android:featureFlag="!other.flag"/></permissions>"#;
        let mut c = SystemConfig::new();
        let mut o = ParseOptions::default();
        o.feature_flags.insert("my.flag".into(), true);
        c.read_file("/system/etc/permissions/x.xml", xml, &Partition::System, &o)
            .unwrap();
        assert!(c.permissions.contains_key("on.P"));
        assert!(!c.permissions.contains_key("off.P"));
        assert!(
            !c.permissions.contains_key("undef.P"),
            "undefined flag = false"
        );
        assert!(c.permissions.contains_key("undef.neg.P"));
    }

    #[test]
    fn malformed_files_are_skipped_not_fatal() {
        let mut c = SystemConfig::new();
        let o = ParseOptions::default();
        c.read_file(
            "/system/etc/permissions/bad.xml",
            "<permissions><permission",
            &Partition::System,
            &o,
        )
        .unwrap();
        c.read_file(
            "/system/etc/permissions/other.xml",
            "<foo/>",
            &Partition::System,
            &o,
        )
        .unwrap();
        c.read_file(
            "/system/etc/permissions/ok.xml",
            "<permissions><feature name=\"f\"/></permissions>",
            &Partition::System,
            &o,
        )
        .unwrap();
        assert!(c.has_system_feature("f", 0));
        assert_eq!(c.warnings.len(), 2);
    }

    #[test]
    fn order_files_puts_platform_xml_last_and_drops_non_xml() {
        let v = order_files(vec![
            ("/system/etc/permissions/platform.xml".into(), "p".into()),
            ("/system/etc/permissions/b.xml".into(), "b".into()),
            ("/system/etc/permissions/readme.txt".into(), "t".into()),
            ("/system/etc/permissions/a.xml".into(), "a".into()),
        ]);
        let names: Vec<&str> = v
            .iter()
            .map(|(p, _)| p.rsplit('/').next().unwrap())
            .collect();
        assert_eq!(names, ["a.xml", "b.xml", "platform.xml"]);
    }

    #[test]
    fn platform_xml_defined_last_conflicts_with_earlier_definition() {
        // read_files orders platform.xml last: a permission defined in an earlier file and again in platform.xml
        // is a duplicate and aborts, as in SystemConfig.
        let mut c = SystemConfig::new();
        let o = ParseOptions::default();
        let r = c.read_files(
            &Partition::System,
            vec![
                (
                    "/system/etc/permissions/platform.xml".into(),
                    "<permissions><permission name=\"d.P\"/></permissions>".into(),
                ),
                (
                    "/system/etc/permissions/z.xml".into(),
                    "<permissions><permission name=\"d.P\"/></permissions>".into(),
                ),
            ],
            &o,
        );
        assert!(matches!(r, Err(ConfigError::DuplicatePermission(_))));
    }

    #[test]
    fn public_native_libraries_list() {
        let mut c = SystemConfig::new();
        c.add_public_native_libraries("# comment\nlibc.so\nlibEGL.so nopreload\n\nlibm.so\n");
        assert_eq!(
            c.shared_library_names(),
            ["libEGL.so", "libc.so", "libm.so"]
        );
        assert!(c.shared_library("libEGL.so").unwrap().is_native);
        assert_eq!(c.shared_library("libc.so").unwrap().filename, "libc.so");
    }

    #[test]
    fn library_dependency_order() {
        let c = cfg(&[(
            "/system/etc/permissions/l.xml",
            r#"<permissions><library name="c" file="/c.jar" dependency="b"/><library name="b" file="/b.jar" dependency="a:missing"/>
               <library name="a" file="/a.jar"/><library name="cyc1" file="/x" dependency="cyc2"/><library name="cyc2" file="/y" dependency="cyc1"/></permissions>"#,
        )]);
        let order: Vec<&str> = c
            .libraries_in_dependency_order()
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        let pos = |n: &str| order.iter().position(|x| *x == n).unwrap();
        assert!(pos("a") < pos("b") && pos("b") < pos("c"));
        assert_eq!(order.len(), 5);
    }

    #[test]
    fn partition_inference_and_flags() {
        assert_eq!(
            Partition::from_path("/vendor/etc/permissions/a.xml"),
            Partition::Vendor
        );
        assert_eq!(
            Partition::from_path("/apex/com.x/etc/permissions/a.xml"),
            Partition::Apex("com.x".into())
        );
        assert_eq!(
            Partition::from_path("/system/etc/sysconfig/a.xml"),
            Partition::System
        );
        let o = ParseOptions::default();
        assert_eq!(Partition::System.allow_flags(&o), ALLOW_ALL);
        assert_ne!(Partition::Product.allow_flags(&o), ALLOW_ALL);
        assert_eq!(
            Partition::Product.allow_flags(&ParseOptions {
                device_initial_sdk: 30,
                ..Default::default()
            }),
            ALLOW_ALL
        );
        assert_eq!(Partition::Vendor.allow_flags(&o) & ALLOW_PERMISSIONS, 0);
    }

    #[test]
    fn aid_names() {
        assert_eq!(aid_for_name("root"), 0);
        assert_eq!(aid_for_name("system"), 1000);
        assert_eq!(aid_for_name("shell"), 2000);
        assert_eq!(aid_for_name("inet"), 3003);
        assert_eq!(aid_for_name("1234"), 1234);
        assert_eq!(aid_for_name("nope"), -1);
    }

    /// Every real file of the image's rootfs, when present (git-ignored extraction by another worker).
    #[test]
    fn real_android_files_parse() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("android/rootfs");
        if !root.is_dir() {
            eprintln!("android/rootfs absent: skipping real SystemConfig test");
            return;
        }
        let mut o = ParseOptions::default();
        for l in include_str!("../tests/real_flags.txt").lines().filter(|l| !l.starts_with('#')) {
            if let Some((n, v)) = l.split_once(' ') {
                o.feature_flags.insert(n.into(), v == "true");
            }
        }
        let mut cfg = SystemConfig::new();
        let mut nfiles = 0;
        let parts: [(&str, Partition); 5] = [
            ("system", Partition::System),
            ("system_ext", Partition::SystemExt),
            ("product", Partition::Product),
            ("vendor", Partition::Vendor),
            ("odm", Partition::Odm),
        ];
        for (dir, part) in parts {
            for sub in ["permissions", "sysconfig"] {
                let d = root.join(dir).join("etc").join(sub);
                let Ok(rd) = std::fs::read_dir(&d) else {
                    continue;
                };
                let mut files = vec![];
                for e in rd.flatten() {
                    if e.path().is_file() {
                        if let Ok(t) = std::fs::read_to_string(e.path()) {
                            files.push((
                                format!("/{dir}/etc/{sub}/{}", e.file_name().to_string_lossy()),
                                t,
                            ));
                        }
                    }
                }
                nfiles += files.len();
                cfg.read_files(&part, files, &o).unwrap();
            }
        }
        // apex modules (permissions inside APEX files are not extracted; plain directories only)
        if let Ok(rd) = std::fs::read_dir(root.join("apex")) {
            for m in rd.flatten() {
                let d = m.path().join("etc/permissions");
                if let Ok(files) = std::fs::read_dir(&d) {
                    let mut v = vec![];
                    for e in files.flatten() {
                        if let Ok(t) = std::fs::read_to_string(e.path()) {
                            v.push((
                                format!(
                                    "/apex/{}/etc/permissions/{}",
                                    m.file_name().to_string_lossy(),
                                    e.file_name().to_string_lossy()
                                ),
                                t,
                            ));
                        }
                    }
                    nfiles += v.len();
                    let part = Partition::Apex(m.file_name().to_string_lossy().into_owned());
                    cfg.read_files(&part, v, &o).unwrap();
                }
            }
        }
        eprintln!(
            "parsed {nfiles} real files: {} permissions, {} splits, {} libs, {} features, {} warnings",
            cfg.permissions.len(),
            cfg.split_permissions.len(),
            cfg.shared_libraries.len(),
            cfg.available_features.len(),
            cfg.warnings.len()
        );
        if nfiles == 0 {
            return;
        }
        // platform.xml facts that every Android build shares
        if cfg.permissions.contains_key("android.permission.INTERNET") {
            assert!(
                cfg.permissions["android.permission.INTERNET"]
                    .gids
                    .contains(&3003)
            );
            assert!(
                cfg.split_permissions
                    .iter()
                    .any(|s| s.split_permission == "android.permission.ACCESS_COARSE_LOCATION")
            );
            assert!(!cfg.system_permissions.is_empty());
        }
        for w in cfg.warnings.iter().filter(|w| w.contains("Got exception")) {
            panic!("real file failed to parse: {w}");
        }
        // vendor extensions (e.g. `automatic-rollback-denylisted-app` in a product sysconfig) are logged and skipped
        for w in cfg.warnings.iter().filter(|w| w.contains("is unknown")) {
            eprintln!("note: {w}");
        }
    }
}
