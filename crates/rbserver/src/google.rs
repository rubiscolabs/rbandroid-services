//! Rubisco's Google services policy: `rbserver --google none|microg|image` (docs/GOOGLE.md is the contract).
//!
//! * `microg` (the product default): microG's GmsCore, GsfProxy and FakeStore run as privileged system apps in place of Google's
//!   `com.google.android.gms` / `com.google.android.gsf` / `com.android.vending`. Nothing of Google's is shipped. The image's own Google
//!   packages (the emulator image of the rig has them, the phone image never does) are not scanned (`skip`) or not installed for any
//!   user (`uninstall`), by the package manager's policy, never by editing the image. microG's APKs are pinned by SHA-256 (the sources
//!   are fetched and verified by `tools/android/google/fetch-microg.sh`), staged under `<data>/system/rubisco/google` with their native
//!   libraries extracted, and scanned from there as `PartitionKind::Product` privileged apps.
//! * `none`: no Google services at all (the image's Google apps are hidden too).
//! * `image`: whatever Google packages the image carries run as they are (the rig's emulator image; never on a product).
//!
//! What microG gets from the platform, each item narrow and generated here: the privapp allowlist (`privapp_xml`), the platform
//! permission `android.permission.FAKE_PACKAGE_SIGNATURE` (declared by [`platform_permissions`], granted only through that allowlist),
//! the restricted signature spoofing rule (package + real signer pinned, `rbpm::policy`), runtime grants (`MicrogGrants`) and the battery
//! optimisation exemption ([`power_whitelist`]).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rbpm::host::{Config, ExtractLibsRequest};
/// The Play services version GmsCore is reported as at least (docs/GOOGLE.md): the client libraries of current apps refuse older ones (YouTube: 261200000),
/// and microG's own release number trails Google's. 263510000 is the library version current YouTube builds were compiled against.
const GMS_REPORTED_MIN_VERSION: i64 = 263_510_000;
use rbpm::policy::{SpoofRule, SystemPackagePolicy, FAKE_PACKAGE_SIGNATURE};
use rbpm::scan::{PartitionKind, ScanPartition};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    None,
    Microg,
    Image,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "none" => Some(Mode::None),
            "microg" => Some(Mode::Microg),
            "image" => Some(Mode::Image),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Mode::None => "none",
            Mode::Microg => "microg",
            Mode::Image => "image",
        }
    }
}

/// The certificate Google's client libraries compare `com.google.android.gms` / `com.android.vending` / `com.google.android.gsf`
/// against (SHA-1 38:91:8A:45:3D:07:19:93:54:F8:B1:9A:F0:5E:C6:56:2C:ED:57:88, Google's long-lived Android release key; public data).
pub const GOOGLE_RELEASE_CERT: &[u8] = include_bytes!("../data/google-release-cert.der");

/// SHA-256 of the certificate microG's releases are signed with (the NOGAPPS Project key, CN none, O=NOGAPPS Project, C=DE).
pub const MICROG_SIGNER_SHA256: &str = "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165";

/// One microG app: the package name it takes over, the directory it is staged in and the APK builds this stack accepts (SHA-256).
pub struct MicrogApp {
    pub package: &'static str,
    pub dir: &'static str,
    pub pinned: &'static [(&'static str, &'static str)],
    /// Part of the `microg` mode without being asked for? (FakeStore is, unless `--google-store none`).
    pub store: bool,
}

pub const MICROG_APPS: &[MicrogApp] = &[
    MicrogApp {
        package: "com.google.android.gms",
        dir: "GmsCore",
        pinned: &[("0.3.18.252432", "1094fa60ace2367ac52bd08d1bd4f33fa8144ba930e355121b28234b8ebbf382")],
        store: false,
    },
    MicrogApp {
        package: "com.google.android.gsf",
        dir: "GsfProxy",
        pinned: &[("0.1.0", "86891b174301f06a1c84187b545a0a2a57044c6b768f3e84e865908743349692")],
        store: false,
    },
    MicrogApp {
        package: "com.android.vending",
        dir: "FakeStore",
        pinned: &[("0.3.18.40226", "3f1bde2f72bca746fbb53b61a32c2a85fcb026f886ee96d6fe9a05de9a6c6d5b")],
        store: true,
    },
];

/// System packages another package replaces in `microg` / `none` mode: not scanned at all (a name can only be one package).
pub const REPLACED: &[&str] = &["com.google.android.gms", "com.google.android.gsf", "com.android.vending"];

/// Google apps of the emulator image that need Play services or a Google account to be of any use: scanned but installed for no user
/// (`pm uninstall -k --user 0`) in `microg` / `none` mode. Apps that stand on their own (the keyboard, TTS, WebView, documents UI,
/// contacts, calendar, clock, the permission controller, networkstack, ...) stay.
pub const GMS_DEPENDENT: &[&str] = &[
    "com.google.android.gm",
    "com.google.android.apps.maps",
    "com.google.android.apps.photos",
    "com.google.android.apps.docs",
    "com.google.android.youtube",
    "com.google.android.apps.youtube.music",
    "com.google.android.apps.messaging",
    "com.google.android.googlequicksearchbox",
    "com.google.android.gms.supervision",
    "com.google.android.configupdater",
    "com.google.android.onetimeinitializer",
    "com.google.android.partnersetup",
    "com.google.android.googlesdksetup",
    "com.google.android.feedback",
    "com.google.android.apps.restore",
    "com.google.android.apps.safetyhub",
    "com.google.android.apps.wellbeing",
    "com.google.android.as",
    "com.google.android.as.oss",
    "com.google.android.odad",
    "com.google.mainline.adservices",
    "com.google.mainline.telemetry",
];

/// Permissions of the privapp allowlist of GmsCore. Everything else microG asks for that is `signature|privileged` is DENIED by name
/// (so the allowlist is complete and the package manager's enforcement stays on). `INSTALL_LOCATION_PROVIDER` is denied on purpose:
/// Rubisco's location service is the platform's `gps` / `network` provider and microG consumes those like any app.
const GMS_ALLOWED: &[&str] = &[FAKE_PACKAGE_SIGNATURE, "android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST", "android.permission.UPDATE_APP_OPS_STATS"];
const GMS_DENIED: &[&str] = &[
    "android.permission.INSTALL_LOCATION_PROVIDER",
    "android.permission.LOCATION_HARDWARE",
    "android.permission.NETWORK_SCAN",
    "android.permission.MODIFY_PHONE_STATE",
    "android.permission.DUMP",
    "android.permission.MANAGE_USB",
    "android.permission.START_ACTIVITIES_FROM_BACKGROUND",
    "android.permission.UPDATE_DEVICE_STATS",
    "android.permission.WATCH_APPOPS",
    "android.permission.INTERACT_ACROSS_USERS",
    "android.permission.INTERACT_ACROSS_PROFILES",
    "android.permission.PROVIDE_REMOTE_CREDENTIALS",
    "android.permission.PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE",
];

/// The runtime permissions GmsCore is granted from the first boot (microG's self-check lists exactly these as required).
pub const GMS_RUNTIME_GRANTS: &[&str] = &[
    "android.permission.ACCESS_COARSE_LOCATION",
    "android.permission.ACCESS_FINE_LOCATION",
    "android.permission.ACCESS_BACKGROUND_LOCATION",
    "android.permission.READ_PHONE_STATE",
    "android.permission.GET_ACCOUNTS",
    "android.permission.POST_NOTIFICATIONS",
    // its self-check lists shared storage as a required permission (its file provider shares files with apps); SMS, overlay and
    // work-profile access are NOT granted: they are for features Rubisco does not offer (phone-number verification by SMS, ...)
    "android.permission.READ_EXTERNAL_STORAGE",
    "android.permission.WRITE_EXTERNAL_STORAGE",
];

#[derive(Clone, Debug)]
pub struct Google {
    pub mode: Mode,
    /// Where `fetch-microg.sh` left the pinned APKs (`com.google.android.gms-*.apk` ...).
    pub src: PathBuf,
    /// `<data>/system/rubisco/google`: staging of the APKs that are scanned.
    pub dir: PathBuf,
    /// `--google-store none`: no FakeStore (`com.android.vending` stays unset; an app store brings its own).
    pub fake_store: bool,
    /// Packages actually staged (empty for `none` / `image`).
    pub staged: Vec<&'static str>,
}

static ACTIVE: OnceLock<Google> = OnceLock::new();

/// The policy of this boot (set by [`Google::activate`]); `None` before the package manager is built.
pub fn active() -> Option<&'static Google> {
    ACTIVE.get()
}

/// Names for the battery-optimisation exemption (`IDeviceIdleController` user allowlist): what microG needs to keep its push connection.
pub fn power_whitelist() -> Vec<String> {
    match active() {
        Some(g) if !g.staged.is_empty() => g.staged.iter().filter(|p| **p == "com.google.android.gms").map(|p| p.to_string()).collect(),
        _ => vec![],
    }
}

/// Permissions of the platform that the image's `framework-res` does not declare (`package_state("android")`).
pub fn platform_permissions(package: &str) -> Vec<(&'static str, i32)> {
    // signature|privileged: only a privileged system app named in a privapp allowlist can hold it
    if package == "android" && active().is_some_and(|g| g.mode == Mode::Microg) {
        vec![(FAKE_PACKAGE_SIGNATURE, 0x12)]
    } else {
        vec![]
    }
}

fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = rbinstalld::sha256::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish().iter().map(|b| format!("{b:02x}")).collect())
}

impl Google {
    /// Resolves the requested mode against what is on disk. `requested == None` is "auto": `microg` when the pinned sources are
    /// available, otherwise `image` (a rig that was not given the sources keeps the image's apps; nothing is hidden by surprise).
    pub fn resolve(requested: Option<Mode>, src: &str, data: &str, fake_store: bool) -> Google {
        // the shell's setting (docs/GOOGLE.md section 7): `<data>/system/rubisco/google.json` `{"mode":"none|microg|image","store":"fakestore|none"}`;
        // a command-line option wins over it
        let conf = std::fs::read_to_string(Path::new(data).join("system/rubisco/google.json")).ok().and_then(|t| rbpm::json::Json::parse(&t).ok());
        let requested = requested.or_else(|| conf.as_ref().and_then(|c| c.s("mode")).and_then(|m| Mode::parse(&m)));
        let fake_store = fake_store && conf.as_ref().and_then(|c| c.s("store")).is_none_or(|s| s != "none");
        let src = PathBuf::from(src);
        let dir = Path::new(data).join("system/rubisco/google");
        let have_src = find_apk(&src, "com.google.android.gms").is_some();
        let mode = match requested {
            Some(Mode::Microg) | None if have_src => Mode::Microg,
            Some(Mode::Microg) => {
                eprintln!("rbserver: google: microG requested but the pinned APKs are not in {} (tools/android/google/fetch-microg.sh): NO Google services", src.display());
                Mode::None
            }
            None => {
                eprintln!("rbserver: google: no microG sources in {}: leaving the image's packages as they are (--google image)", src.display());
                Mode::Image
            }
            Some(m) => m,
        };
        Google { mode, src, dir, fake_store, staged: vec![] }
    }

    /// Verifies and stages the microG APKs; the policy is then final and published ([`active`]). `extract` extracts native libraries
    /// (the installer daemon). Returns the log lines.
    pub fn activate(self, abi: &str, isa: &str, extract: &dyn Fn(&ExtractLibsRequest) -> Result<(), String>) -> (&'static Google, Vec<String>) {
        let (g, log) = self.prepare(abi, isa, extract);
        let _ = ACTIVE.set(g);
        (ACTIVE.get().unwrap(), log)
    }

    /// Verifies and stages without publishing (tests).
    pub fn prepare(mut self, abi: &str, isa: &str, extract: &dyn Fn(&ExtractLibsRequest) -> Result<(), String>) -> (Google, Vec<String>) {
        let mut log = vec![];
        if self.mode == Mode::Microg {
            for app in MICROG_APPS {
                if app.store && !self.fake_store {
                    continue;
                }
                match self.stage_one(app, abi, isa, extract) {
                    Ok(msg) => {
                        log.push(msg);
                        self.staged.push(app.package);
                    }
                    Err(e) => log.push(format!("google: {}: NOT staged: {e}", app.package)),
                }
            }
            if !self.staged.contains(&"com.google.android.gms") {
                log.push("google: GmsCore could not be staged: falling back to NO Google services".into());
                self.mode = Mode::None;
                self.staged.clear();
            }
        }
        log.push(format!("google: mode {}, staged {:?}", self.mode.name(), self.staged));
        (self, log)
    }

    fn stage_one(&self, app: &MicrogApp, abi: &str, isa: &str, extract: &dyn Fn(&ExtractLibsRequest) -> Result<(), String>) -> Result<String, String> {
        let src = find_apk(&self.src, app.package).ok_or_else(|| format!("no {}-*.apk in {}", app.package, self.src.display()))?;
        let digest = sha256_file(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        let Some((version, _)) = app.pinned.iter().find(|(_, d)| *d == digest) else {
            return Err(format!("{} has SHA-256 {digest}, which is not one of the pinned microG builds {:?}", src.display(), app.pinned.iter().map(|p| p.0).collect::<Vec<_>>()));
        };
        let dir = self.dir.join("priv-app").join(app.dir);
        let apk = dir.join(format!("{}.apk", app.dir));
        let stamp = dir.join("sha256");
        let up_to_date = std::fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == digest) && apk.exists();
        if !up_to_date {
            for d in [&self.dir, &self.dir.join("priv-app"), &dir] {
                std::fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
                set_mode(d, 0o755);
            }
            let _ = std::fs::remove_dir_all(dir.join("lib"));
            let tmp = dir.join(".apk.part");
            std::fs::copy(&src, &tmp).map_err(|e| format!("copy {}: {e}", src.display()))?;
            set_mode(&tmp, 0o644);
            std::fs::rename(&tmp, &apk).map_err(|e| format!("rename: {e}"))?;
        }
        let lib = dir.join("lib").join(isa);
        if !lib.exists() {
            let req = ExtractLibsRequest { apk_paths: vec![apk.display().to_string()], lib_dir: lib.display().to_string(), abi: abi.to_string(), package: app.package.to_string() };
            extract(&req).map_err(|e| format!("native libraries: {e}"))?;
        }
        if !up_to_date {
            let mut f = std::fs::File::create(&stamp).map_err(|e| e.to_string())?;
            let _ = f.write_all(digest.as_bytes());
        }
        Ok(format!("google: {} {version} staged at {} ({})", app.package, apk.display(), if up_to_date { "already" } else { "copied" }))
    }

    /// The package manager's side of the policy: what the image's packages do, and the spoofing rule.
    pub fn configure_pm(&self, cfg: &mut Config) {
        let mut pol = SystemPackagePolicy::default();
        cfg.signature_spoof.clear();
        let managed = GMS_DEPENDENT.iter().map(|s| s.to_string());
        match self.mode {
            Mode::Image => pol.reinstate = managed.chain(REPLACED.iter().map(|s| s.to_string())).collect(),
            Mode::None => {
                pol.skip = REPLACED.iter().map(|s| s.to_string()).collect();
                pol.uninstall = managed.collect();
            }
            Mode::Microg => {
                // the packages microG replaces are not scanned from the image; without FakeStore, `com.android.vending` is simply absent
                pol.skip = REPLACED.iter().map(|s| s.to_string()).collect();
                pol.replacements = vec![self.dir.join("priv-app").display().to_string()];
                pol.uninstall = managed.collect();
                let signer: Vec<u8> = (0..MICROG_SIGNER_SHA256.len()).step_by(2).map(|i| u8::from_str_radix(&MICROG_SIGNER_SHA256[i..i + 2], 16).unwrap()).collect();
                // GmsCore and FakeStore are Google's packages to the client libraries; GsfProxy is not spoofed (microG's own docs)
                cfg.signature_spoof = ["com.google.android.gms", "com.android.vending"]
                    .iter()
                    .map(|p| SpoofRule { package: (*p).into(), real_signers_sha256: vec![signer.clone()], fake_signature: GOOGLE_RELEASE_CERT.to_vec(), min_version_code: if *p == "com.google.android.gms" { GMS_REPORTED_MIN_VERSION } else { 0 } })
                    .collect();
            }
        }
        cfg.system_policy = pol;
    }

    /// The partition the staged apps are scanned from.
    pub fn partition(&self) -> Option<ScanPartition> {
        (!self.staged.is_empty()).then(|| ScanPartition::new(&self.dir.join("priv-app").display().to_string(), PartitionKind::Product, true))
    }
}

fn set_mode(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
}

/// `<package>-<versionCode>.apk` with the highest version code in `dir`.
pub fn find_apk(dir: &Path, package: &str) -> Option<PathBuf> {
    let prefix = format!("{package}-");
    let mut best: Option<(u64, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(&prefix).and_then(|r| r.strip_suffix(".apk")) else { continue };
        let Ok(v) = rest.parse::<u64>() else { continue };
        if best.as_ref().is_none_or(|(b, _)| v > *b) {
            best = Some((v, e.path()));
        }
    }
    best.map(|(_, p)| p)
}

/// The privapp allowlist of the staged microG apps (what `/product/etc/permissions/privapp-permissions-*.xml` would hold).
pub fn privapp_xml(staged: &[&str]) -> String {
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- generated by rbserver google.rs from docs/GOOGLE.md section 3: nothing else is allowed -->\n<permissions>\n");
    for p in staged {
        match *p {
            "com.google.android.gms" => {
                x.push_str("    <privapp-permissions package=\"com.google.android.gms\">\n");
                for a in GMS_ALLOWED {
                    x.push_str(&format!("        <permission name=\"{a}\"/>\n"));
                }
                for d in GMS_DENIED {
                    x.push_str(&format!("        <deny-permission name=\"{d}\"/>\n"));
                }
                x.push_str("    </privapp-permissions>\n");
            }
            // GsfProxy and FakeStore ask for no signature|privileged permission: an empty entry
            other => x.push_str(&format!("    <privapp-permissions package=\"{other}\"/>\n")),
        }
    }
    x.push_str("</permissions>\n");
    x
}

/// Adds the generated allowlist to the permission service's system configuration (before the service is built).
pub fn extend_system_config(cfg: &mut rbperm::SystemConfig, g: &Google) {
    if g.staged.is_empty() {
        return;
    }
    let mut o = rbperm::sysconfig::ParseOptions::default();
    for l in include_str!("../../rbperm/tests/real_flags.txt").lines().filter(|l| !l.starts_with('#')) {
        if let Some((n, v)) = l.split_once(' ') {
            o.feature_flags.insert(n.into(), v == "true");
        }
    }
    let files = vec![("/product/etc/permissions/privapp-permissions-rubisco-google.xml".to_string(), privapp_xml(&g.staged))];
    if let Err(e) = cfg.read_files(&rbperm::sysconfig::Partition::Product, files, &o) {
        eprintln!("rbserver: google: privapp allowlist: {e:?}");
    }
}

/// Google apps microG does not know as Google's (its tables `KNOWN_GOOGLE_PACKAGES` / `KNOWN_GOOGLE_APP_CERT_HASHES` lack stock
/// YouTube): its accounts provider refuses them with "Access denied, missing google package permission or GET_ACCOUNTS" and
/// YouTube answers with "Failed to fetch kids onboarding status, finishing the App" -- it closes seconds after it opens.
/// Real Play services answers a Google-signed app's account query without `GET_ACCOUNTS`; the platform here holds that
/// permission for exactly these packages while they are signed by the pinned Google certificates (SHA-256, from the APK:
/// `apksigner verify --print-certs`; the first is the rotated signer, the second the original of its lineage). Nothing else
/// changes for them: the accounts they can see are still decided by `accountface`.
pub const PINNED_GOOGLE_APP_GRANTS: &[(&str, &[&str], &[&str])] = &[(
    "com.google.android.youtube",
    &["92f3de46ad2b6115d410ca83e4c78381f91166bb7487b12bf3783a37e3945f53", "7fd2cea30c3a6022eb29419ce8f6f92ce8a4bd35b0cc879ed3cca6cbf5e9992d"],
    &["android.permission.GET_ACCOUNTS"],
)];

/// Apps that must not see the device's Google accounts while microG is the Google provider. Stock YouTube lists the account in its
/// chooser, asks microG for tokens of `accounts.reauth` / `youtube.force-ssl` / `identity.lateimpersonation`, and Google's server
/// answers every request with `Error=ServiceDisabled` ("This app is not authorized to request unreviewed high risk scopes",
/// microG log `GmsHttpFormClient`); after four refusals YouTube logs "User needs to (re)enter credentials" and finishes its
/// activity (looks like a crash right after "choose an account"). Signed out it runs. Overrides an explicit visibility entry.
pub const ACCOUNTS_HIDDEN_FROM: &[&str] = &["com.google.android.youtube"];

/// True when `package` must see no accounts (see [`ACCOUNTS_HIDDEN_FROM`]); only in microG mode.
pub fn accounts_hidden_from(package: &str) -> bool {
    active().is_some_and(|g| g.mode == Mode::Microg) && ACCOUNTS_HIDDEN_FROM.contains(&package)
}

/// [`PINNED_GOOGLE_APP_GRANTS`] for the permission service (microG mode only).
pub fn pinned_app_grants() -> Vec<rbperm::PinnedAppGrant> {
    PINNED_GOOGLE_APP_GRANTS
        .iter()
        .map(|(p, d, perms)| rbperm::PinnedAppGrant {
            package: p.to_string(),
            signer_digests: d.iter().map(|s| s.to_string()).collect(),
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        })
        .collect()
}

/// `DefaultPermissionGrantPolicy` of the stack: GmsCore's runtime permissions.
pub struct MicrogGrants;

impl rbperm::manager::DefaultGrants for MicrogGrants {
    fn default_grants(&self, package: &rbperm::PackageState, _user_id: i32) -> Vec<rbperm::manager::DefaultGrant> {
        if package.package_name != "com.google.android.gms" || !package.is_privileged {
            return vec![];
        }
        vec![rbperm::manager::DefaultGrant {
            package: package.package_name.clone(),
            permissions: GMS_RUNTIME_GRANTS.iter().map(|s| s.to_string()).collect(),
            system_fixed: false,
            ignore_system_package: true,
            whitelist_restricted_permissions: true,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_names_every_privileged_permission_of_gmscore() {
        let x = privapp_xml(&["com.google.android.gms", "com.google.android.gsf"]);
        assert!(x.contains("<permission name=\"android.permission.FAKE_PACKAGE_SIGNATURE\"/>"));
        assert!(x.contains("<deny-permission name=\"android.permission.INSTALL_LOCATION_PROVIDER\"/>"));
        assert!(x.contains("package=\"com.google.android.gsf\""));
        // the XML is read by the platform's own parser
        let mut cfg = rbperm::SystemConfig::new();
        cfg.read_files(&rbperm::sysconfig::Partition::Product, vec![("/product/etc/permissions/p.xml".into(), x)], &rbperm::sysconfig::ParseOptions::default()).unwrap();
    }

    #[test]
    fn policy_per_mode() {
        let mut cfg = Config::default();
        let g = |m| Google { mode: m, src: "/x".into(), dir: "/y".into(), fake_store: true, staged: vec![] };
        g(Mode::Image).configure_pm(&mut cfg);
        assert!(cfg.system_policy.skip.is_empty() && cfg.signature_spoof.is_empty());
        assert!(cfg.system_policy.reinstate.contains(&"com.google.android.gms".to_string()));
        g(Mode::Microg).configure_pm(&mut cfg);
        assert_eq!(cfg.system_policy.skip.len(), 3);
        assert_eq!(cfg.signature_spoof.len(), 2, "gms and the store, never gsf");
        assert!(cfg.signature_spoof.iter().all(|r| r.fake_signature == GOOGLE_RELEASE_CERT));
        g(Mode::None).configure_pm(&mut cfg);
        assert!(cfg.signature_spoof.is_empty() && !cfg.system_policy.uninstall.is_empty());
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbgoogle-{name}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn an_apk_that_is_not_pinned_is_never_staged_and_gmscore_missing_means_no_google_at_all() {
        let (src, data) = (scratch("src"), scratch("data"));
        std::fs::write(src.join("com.google.android.gms-1.apk"), b"not microg").unwrap();
        let g = Google::resolve(Some(Mode::Microg), src.to_str().unwrap(), data.to_str().unwrap(), true);
        assert_eq!(g.mode, Mode::Microg, "the file is there: microG is tried");
        let (g, log) = g.prepare("x86_64", "x86_64", &|_| Ok(()));
        assert_eq!(g.mode, Mode::None, "an unpinned GmsCore: no Google services, not an unverified one");
        assert!(g.staged.is_empty() && g.partition().is_none());
        assert!(log.iter().any(|l| l.contains("not one of the pinned")), "{log:?}");
        assert!(!data.join("system/rubisco/google/priv-app").exists(), "nothing was copied");
        // no sources at all: `microg` requested -> none; auto -> image
        let empty = scratch("empty");
        assert_eq!(Google::resolve(Some(Mode::Microg), empty.to_str().unwrap(), data.to_str().unwrap(), true).mode, Mode::None);
        assert_eq!(Google::resolve(None, empty.to_str().unwrap(), data.to_str().unwrap(), true).mode, Mode::Image);
        let _ = std::fs::remove_dir_all(src);
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(empty);
    }

    #[test]
    fn the_shells_setting_file_decides_when_no_option_is_given_and_an_option_wins() {
        let (src, data) = (scratch("src2"), scratch("data2"));
        std::fs::create_dir_all(data.join("system/rubisco")).unwrap();
        std::fs::write(data.join("system/rubisco/google.json"), r#"{"mode":"none","store":"none"}"#).unwrap();
        let g = Google::resolve(None, src.to_str().unwrap(), data.to_str().unwrap(), true);
        assert_eq!((g.mode, g.fake_store), (Mode::None, false));
        assert_eq!(Google::resolve(Some(Mode::Image), src.to_str().unwrap(), data.to_str().unwrap(), true).mode, Mode::Image);
        let _ = std::fs::remove_dir_all(src);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn pinned_hashes_are_sha256() {
        for a in MICROG_APPS {
            for (_, h) in a.pinned {
                assert_eq!(h.len(), 64);
            }
        }
        assert_eq!(rbinstalld::sha256::sha256(GOOGLE_RELEASE_CERT).len(), 32);
    }
}
