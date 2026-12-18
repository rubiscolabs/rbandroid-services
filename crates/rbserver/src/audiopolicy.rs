//! The link from system_server to `audioserver`: its `NativePermissionController` (Android 16 `AudioServerPermissionProvider`).
//!
//! audioserver refuses every `AudioTrack` of an app until system_server told it which package belongs to which uid and which uids hold the audio permissions:
//! `AudioFlinger createTrack` -> `NPC::validatedUidPackagePair: controller never populated by system_server` (EX_ILLEGAL_STATE, found by the hw test app).
//! Sequence of the real service (`AudioServerPermissionProvider.onServiceStart` / `onModifyPackageState` / `onPermissionStateChanged`):
//! * `IAudioPolicyService.getPermissionController()` on `media.audio_policy` (transaction 113 of the 116 + methods of the image's AIDL: table from `framework.jar`);
//! * `INativePermissionController.populatePackagesForUids(List<UidPackageState>)` (1), `updatePackagesForUid(UidPackageState)` (2) and
//!   `populatePermissionState(byte PermissionEnum, int[] uids)` (3) (table and parcel layouts from the dex of `com.android.media.permission.*`).
//! Parcelables are structured AIDL parcelables: `[size incl. itself][fields...]`, lists as `[n]([1][parcelable])*`.
//! A thread looks for the service every 2 s, (re)populates when audioserver (re)starts, and pushes the differences of the installed packages and the permission holders
//! (the package manager has no observer to hook: the poll is 2 s and compares snapshots).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbbinder::{PResult, Parcel, SpIBinder};

pub const APS_DESCRIPTOR: &str = "android.media.IAudioPolicyService";
pub const APS_GET_PERMISSION_CONTROLLER: u32 = 113;
pub const NPC_DESCRIPTOR: &str = "com.android.media.permission.INativePermissionController";
const NPC_POPULATE_PACKAGES: u32 = 1;
const NPC_UPDATE_PACKAGES: u32 = 2;
const NPC_POPULATE_PERMISSION: u32 = 3;

/// `AudioServerPermissionProvider.MONITORED_PERMS` indexed by `PermissionEnum`.
pub const MONITORED_PERMS: [&str; 16] = [
    "android.permission.RECORD_AUDIO",
    "android.permission.MODIFY_AUDIO_ROUTING",
    "android.permission.MODIFY_AUDIO_SETTINGS",
    "android.permission.MODIFY_PHONE_STATE",
    "android.permission.MODIFY_DEFAULT_AUDIO_EFFECTS",
    "android.permission.WRITE_SECURE_SETTINGS",
    "android.permission.CALL_AUDIO_INTERCEPTION",
    "android.permission.ACCESS_ULTRASOUND",
    "android.permission.CAPTURE_AUDIO_OUTPUT",
    "android.permission.CAPTURE_MEDIA_OUTPUT",
    "android.permission.CAPTURE_AUDIO_HOTWORD",
    "android.permission.CAPTURE_TUNER_AUDIO_INPUT",
    "android.permission.CAPTURE_VOICE_COMMUNICATION_OUTPUT",
    "android.permission.BLUETOOTH_CONNECT",
    "android.permission.BYPASS_CONCURRENT_RECORD_AUDIO_RESTRICTION",
    "android.permission.MODIFY_AUDIO_SETTINGS_PRIVILEGED",
];

/// Uids that are not packages but hold audio permissions by the platform's static assignment (`NONPACKAGE_UIDS`: media, cameraserver).
const NONPACKAGE_UIDS: [i32; 2] = [1013, 1047];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PackageEntry {
    pub package: String,
    pub target_sdk: i32,
    pub playback_capture_allowed: bool,
}

/// What system_server knows (the package manager and the permission service).
pub trait Source: Send + Sync {
    /// `(app id, package, target sdk)` of every installed package of user 0.
    fn packages(&self) -> Vec<(i32, String, i32)>;
    /// Does the uid hold the permission (the permission service's answer, `checkUidPermission`).
    fn holds(&self, permission: &str, uid: i32) -> bool;
}

fn write_package_state(p: &mut Parcel, e: &PackageEntry) {
    p.write_i32(1); // writeTypedList element: non-null
    let start = p.data_position();
    p.write_i32(0); // size, patched below
    p.write_string16(Some(&e.package));
    p.write_i32(e.target_sdk);
    p.write_bool(e.playback_capture_allowed);
    let end = p.data_position();
    p.set_data_position(start).unwrap();
    p.write_i32((end - start) as i32);
    p.set_data_position(end).unwrap();
}

/// `UidPackageState.writeToParcel` (the typed-object presence word is written by the caller).
pub fn write_uid_package_state(p: &mut Parcel, uid: i32, packages: &[PackageEntry]) {
    let start = p.data_position();
    p.write_i32(0);
    p.write_i32(uid);
    p.write_i32(packages.len() as i32);
    for e in packages {
        write_package_state(p, e);
    }
    let end = p.data_position();
    p.set_data_position(start).unwrap();
    p.write_i32((end - start) as i32);
    p.set_data_position(end).unwrap();
}

/// The reader of the same (tests; and what the fake controller of the tests uses).
pub fn read_uid_package_state(p: &mut Parcel) -> PResult<(i32, Vec<PackageEntry>)> {
    let start = p.data_position();
    let size = p.read_i32()?;
    let uid = p.read_i32()?;
    let n = p.read_i32()?;
    let mut v = vec![];
    for _ in 0..n.max(0) {
        if p.read_i32()? == 0 {
            continue;
        }
        let s = p.data_position();
        let len = p.read_i32()?;
        let package = p.read_string16()?.unwrap_or_default();
        let target_sdk = p.read_i32()?;
        let playback_capture_allowed = p.read_bool()?;
        p.set_data_position(s + len as usize)?;
        v.push(PackageEntry { package, target_sdk, playback_capture_allowed });
    }
    p.set_data_position(start + size as usize)?;
    Ok((uid, v))
}

/// system_server's own answers: the package manager's installed applications and the permission service.
pub struct SystemSource {
    pub pkgs: Arc<crate::pmglue::Pkgs>,
    pub perms: Arc<dyn rbsvc_am::PermissionQuery>,
}

impl Source for SystemSource {
    fn packages(&self) -> Vec<(i32, String, i32)> {
        use rbpm::pm::Caller;
        self.pkgs.pm.with_pm(|pm| pm.get_installed_applications(Caller::system(), 0, 0)).into_iter().map(|a| (a.uid, a.package_name, a.target_sdk_version)).collect()
    }
    fn holds(&self, permission: &str, uid: i32) -> bool {
        self.perms.check_permission(permission, -1, uid)
    }
}

/// Starts the sync thread against `media.audio_policy` of the service manager `cm` (system.rs, once the package and permission services exist).
pub fn wire(cm: SpIBinder, src: Arc<dyn Source>) {
    crate::audioface::set_policy(Arc::new(BinderPolicy::new(cm.clone())));
    let sync = NativePermissionSync::new(src);
    spawn(sync, Arc::new(move || crate::sm::get_service(&cm, "media.audio_policy").ok().flatten()));
}

#[derive(Default)]
struct Pushed {
    packages: BTreeMap<i32, BTreeSet<PackageEntry>>,
    permissions: Vec<Vec<i32>>,
}

pub struct NativePermissionSync {
    src: Arc<dyn Source>,
    pushed: Mutex<Pushed>,
    controller: Mutex<Option<SpIBinder>>,
}

fn call(b: &SpIBinder, descriptor: &str, code: u32, args: impl FnOnce(&mut Parcel)) -> Result<Parcel, String> {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    args(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(|e| format!("transact {code}: {e}"))?;
    r.rewind();
    // AIDL status: 0 = no exception
    match r.read_i32() {
        Ok(0) => Ok(r),
        Ok(code) => Err(format!("exception {code} from {descriptor} #{code}")),
        Err(e) => Err(format!("reply of {descriptor}: {e}")),
    }
}

impl NativePermissionSync {
    pub fn new(src: Arc<dyn Source>) -> Arc<NativePermissionSync> {
        Arc::new(NativePermissionSync { src, pushed: Mutex::new(Pushed::default()), controller: Mutex::new(None) })
    }

    fn snapshot(&self) -> (BTreeMap<i32, BTreeSet<PackageEntry>>, Vec<Vec<i32>>) {
        let mut pk: BTreeMap<i32, BTreeSet<PackageEntry>> = BTreeMap::new();
        for (uid, package, target_sdk) in self.src.packages() {
            pk.entry(uid).or_default().insert(PackageEntry { package, target_sdk, playback_capture_allowed: false });
        }
        let mut uids: BTreeSet<i32> = pk.keys().copied().collect();
        uids.extend(NONPACKAGE_UIDS);
        let perms = MONITORED_PERMS
            .iter()
            .map(|p| uids.iter().copied().filter(|u| self.src.holds(p, *u)).collect::<Vec<i32>>())
            .collect();
        (pk, perms)
    }

    /// Asks the policy service for its controller and pushes EVERYTHING (the real `onServiceStart`).
    pub fn attach(&self, aps: &SpIBinder) -> Result<(), String> {
        let mut r = call(aps, APS_DESCRIPTOR, APS_GET_PERMISSION_CONTROLLER, |_| {})?;
        let ctl = r.read_strong_binder().map_err(|e| format!("getPermissionController: {e}"))?.ok_or("getPermissionController: null controller")?;
        let (pk, perms) = self.snapshot();
        call(&ctl, NPC_DESCRIPTOR, NPC_POPULATE_PACKAGES, |d| {
            d.write_i32(pk.len() as i32);
            for (uid, set) in &pk {
                d.write_i32(1);
                write_uid_package_state(d, *uid, &set.iter().cloned().collect::<Vec<_>>());
            }
        })?;
        for (i, uids) in perms.iter().enumerate() {
            call(&ctl, NPC_DESCRIPTOR, NPC_POPULATE_PERMISSION, |d| {
                d.write_i32(i as i32); // writeByte
                d.write_i32_array(Some(uids));
            })?;
        }
        *self.pushed.lock().unwrap() = Pushed { packages: pk, permissions: perms };
        *self.controller.lock().unwrap() = Some(ctl);
        Ok(())
    }

    /// Pushes what changed since the last push (new / removed packages, permission holders). `Err`: the controller is gone (audioserver restarted).
    pub fn refresh(&self) -> Result<usize, String> {
        let Some(ctl) = self.controller.lock().unwrap().clone() else { return Ok(0) };
        let (pk, perms) = self.snapshot();
        let mut sent = 0;
        let (old_pk, old_perms) = {
            let g = self.pushed.lock().unwrap();
            (g.packages.clone(), g.permissions.clone())
        };
        let uids: BTreeSet<i32> = pk.keys().chain(old_pk.keys()).copied().collect();
        for uid in uids {
            if pk.get(&uid) != old_pk.get(&uid) {
                let list: Vec<PackageEntry> = pk.get(&uid).map(|s| s.iter().cloned().collect()).unwrap_or_default();
                call(&ctl, NPC_DESCRIPTOR, NPC_UPDATE_PACKAGES, |d| {
                    d.write_i32(1);
                    write_uid_package_state(d, uid, &list);
                })?;
                sent += 1;
            }
        }
        for (i, uids) in perms.iter().enumerate() {
            if old_perms.get(i) != Some(uids) {
                call(&ctl, NPC_DESCRIPTOR, NPC_POPULATE_PERMISSION, |d| {
                    d.write_i32(i as i32);
                    d.write_i32_array(Some(uids));
                })?;
                sent += 1;
            }
        }
        *self.pushed.lock().unwrap() = Pushed { packages: pk, permissions: perms };
        Ok(sent)
    }

    pub fn detach(&self) {
        *self.controller.lock().unwrap() = None;
    }

    pub fn attached(&self) -> bool {
        self.controller.lock().unwrap().is_some()
    }
}

const APS_INIT_STREAM_VOLUME: u32 = 19;
const APS_SET_STREAM_VOLUME_INDEX: u32 = 20;
/// `AudioDeviceType.OUT_DEFAULT`: an index for the default device applies to every output without a more specific one.
const OUT_DEFAULT: i32 = 129;

/// `AudioSystem.initStreamVolume(stream, min, max)` + `setStreamVolumeIndex(stream, OUT_DEFAULT, index, muted)` on `media.audio_policy` (the second half of what
/// `AudioService` tells audioserver). `AudioDeviceDescription` is a structured parcelable: `[size][type][connection String]`.
pub struct BinderPolicy {
    cm: SpIBinder,
    cached: Mutex<Option<SpIBinder>>,
    inited: Mutex<BTreeSet<i32>>,
}

impl BinderPolicy {
    pub fn new(cm: SpIBinder) -> BinderPolicy {
        BinderPolicy { cm, cached: Mutex::new(None), inited: Mutex::new(BTreeSet::new()) }
    }

    fn aps(&self) -> Option<SpIBinder> {
        let mut c = self.cached.lock().unwrap();
        if c.as_ref().map(|b| b.ping()).unwrap_or(false) {
            return c.clone();
        }
        *c = crate::sm::get_service(&self.cm, "media.audio_policy").ok().flatten();
        self.inited.lock().unwrap().clear();
        c.clone()
    }
}

impl crate::audioface::PolicyClient for BinderPolicy {
    fn stream_volume(&self, stream: i32, min: i32, max: i32, index: i32, muted: bool) {
        let Some(aps) = self.aps() else { return };
        if self.inited.lock().unwrap().insert(stream) {
            if let Err(e) = call(&aps, APS_DESCRIPTOR, APS_INIT_STREAM_VOLUME, |d| {
                d.write_i32(stream);
                d.write_i32(min);
                d.write_i32(max);
            }) {
                eprintln!("rbserver: audio: initStreamVolume({stream}, {min}, {max}): {e}");
                self.inited.lock().unwrap().remove(&stream);
                return;
            }
        }
        let r = call(&aps, APS_DESCRIPTOR, APS_SET_STREAM_VOLUME_INDEX, |d| {
            d.write_i32(stream);
            d.write_i32(1); // typed object: present
            let start = d.data_position();
            d.write_i32(0);
            d.write_i32(OUT_DEFAULT);
            d.write_str16("");
            let end = d.data_position();
            d.set_data_position(start).unwrap();
            d.write_i32((end - start) as i32);
            d.set_data_position(end).unwrap();
            d.write_i32(index);
            d.write_bool(muted);
        });
        if let Err(e) = r {
            eprintln!("rbserver: audio: setStreamVolumeIndex({stream}, {index}, muted {muted}): {e}");
        }
    }

    fn reset(&self) {
        self.inited.lock().unwrap().clear();
    }
}

/// The background thread: finds `media.audio_policy` (through `find`), attaches, refreshes every 2 s, attaches again when the service restarted.
pub fn spawn(sync: Arc<NativePermissionSync>, find: Arc<dyn Fn() -> Option<SpIBinder> + Send + Sync>) {
    let _ = std::thread::Builder::new().name("rbaudio-npc".into()).spawn(move || {
        let mut last: Option<SpIBinder> = None;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let Some(aps) = find() else {
                if sync.attached() {
                    sync.detach();
                    last = None;
                }
                continue;
            };
            let same = last.as_ref().map(|l| l.ptr_eq(&aps)).unwrap_or(false);
            if !same || !sync.attached() {
                match sync.attach(&aps) {
                    Ok(()) => {
                        eprintln!("rbserver: audio: audioserver's permission controller populated ({} packages)", sync.pushed.lock().unwrap().packages.values().map(|s| s.len()).sum::<usize>());
                        last = Some(aps);
                        // audioserver (re)started: its stream volume ranges / indexes start from nothing (`checkAndSetVolume failed, requesting volume range init`)
                        crate::audioface::on_audioserver_started();
                    }
                    Err(e) => {
                        eprintln!("rbserver: audio: cannot populate audioserver's permission controller: {e}");
                        sync.detach();
                    }
                }
            } else if let Err(e) = sync.refresh() {
                eprintln!("rbserver: audio: audioserver's permission controller went away ({e})");
                sync.detach();
                last = None;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::binder::FnService;

    struct Src(Mutex<Vec<(i32, String, i32)>>, Mutex<BTreeSet<(String, i32)>>);
    impl Source for Src {
        fn packages(&self) -> Vec<(i32, String, i32)> {
            self.0.lock().unwrap().clone()
        }
        fn holds(&self, permission: &str, uid: i32) -> bool {
            self.1.lock().unwrap().contains(&(permission.to_string(), uid))
        }
    }

    type Calls = Arc<Mutex<Vec<String>>>;

    fn fake_controller(calls: Calls) -> SpIBinder {
        SpIBinder::new_local(FnService {
            descriptor: NPC_DESCRIPTOR.into(),
            f: move |code: u32, d: &mut Parcel, r: &mut Parcel, _f: u32| {
                assert!(d.enforce_interface(NPC_DESCRIPTOR));
                match code {
                    NPC_POPULATE_PACKAGES => {
                        let n = d.read_i32().unwrap();
                        for _ in 0..n {
                            assert_eq!(d.read_i32().unwrap(), 1);
                            let (uid, p) = read_uid_package_state(d).unwrap();
                            calls.lock().unwrap().push(format!("populate uid {uid}: {}", p.iter().map(|e| format!("{}@{}", e.package, e.target_sdk)).collect::<Vec<_>>().join(",")));
                        }
                    }
                    NPC_UPDATE_PACKAGES => {
                        assert_eq!(d.read_i32().unwrap(), 1);
                        let (uid, p) = read_uid_package_state(d).unwrap();
                        calls.lock().unwrap().push(format!("update uid {uid}: {}", p.len()));
                    }
                    NPC_POPULATE_PERMISSION => {
                        let perm = d.read_i32().unwrap();
                        let uids = d.read_i32_array().unwrap().unwrap();
                        calls.lock().unwrap().push(format!("perm {perm}: {uids:?}"));
                    }
                    _ => panic!("code {code}"),
                }
                r.write_no_exception();
                0
            },
        })
    }

    fn fake_policy(ctl: SpIBinder) -> SpIBinder {
        SpIBinder::new_local(FnService {
            descriptor: APS_DESCRIPTOR.into(),
            f: move |code: u32, d: &mut Parcel, r: &mut Parcel, _f: u32| {
                assert!(d.enforce_interface(APS_DESCRIPTOR));
                assert_eq!(code, APS_GET_PERMISSION_CONTROLLER);
                r.write_no_exception();
                r.write_strong_binder(Some(&ctl));
                0
            },
        })
    }

    #[test]
    fn the_uid_package_parcel_has_the_aidl_structure() {
        let mut p = Parcel::new();
        write_uid_package_state(&mut p, 10101, &[PackageEntry { package: "com.roblox.client".into(), target_sdk: 35, playback_capture_allowed: false }]);
        p.rewind();
        let total = p.data_size();
        assert_eq!(p.read_i32().unwrap() as usize, total, "the size prefix counts itself and everything after it");
        assert_eq!(p.read_i32().unwrap(), 10101);
        assert_eq!(p.read_i32().unwrap(), 1, "one package");
        assert_eq!(p.read_i32().unwrap(), 1, "typed list element: non-null");
        let len = p.read_i32().unwrap() as usize;
        assert_eq!(len, 4 + 40 + 4 + 4, "size word + 'com.roblox.client' as a String16 (4 + (17 + 1) * 2) + targetSdk + the bool word");
        p.rewind();
        assert_eq!(read_uid_package_state(&mut p).unwrap().1[0].package, "com.roblox.client");
    }

    #[test]
    fn attach_populates_everything_and_refresh_pushes_only_differences() {
        let calls: Calls = Default::default();
        let src = Arc::new(Src(Mutex::new(vec![(10101, "com.roblox.client".into(), 35)]), Mutex::new([("android.permission.RECORD_AUDIO".to_string(), 10101)].into_iter().collect())));
        let sync = NativePermissionSync::new(src.clone());
        let aps = fake_policy(fake_controller(calls.clone()));
        sync.attach(&aps).unwrap();
        {
            let c = calls.lock().unwrap();
            assert_eq!(c[0], "populate uid 10101: com.roblox.client@35");
            assert_eq!(c.iter().filter(|l| l.starts_with("perm ")).count(), 16, "every PermissionEnum is populated, empty or not");
            assert!(c.contains(&"perm 0: [10101]".to_string()), "RECORD_AUDIO holder");
        }
        calls.lock().unwrap().clear();
        assert_eq!(sync.refresh().unwrap(), 0, "nothing changed: nothing sent");
        assert!(calls.lock().unwrap().is_empty());
        // an app is installed and gets MODIFY_AUDIO_SETTINGS; another one is removed
        src.0.lock().unwrap().push((10102, "org.example.game".into(), 36));
        src.1.lock().unwrap().insert(("android.permission.MODIFY_AUDIO_SETTINGS".into(), 10102));
        assert_eq!(sync.refresh().unwrap(), 2);
        assert_eq!(*calls.lock().unwrap(), vec!["update uid 10102: 1".to_string(), "perm 2: [10102]".to_string()]);
        calls.lock().unwrap().clear();
        src.0.lock().unwrap().remove(0);
        sync.refresh().unwrap();
        assert!(calls.lock().unwrap().contains(&"update uid 10101: 0".to_string()), "an uninstalled package is sent with an empty list");
    }
}
