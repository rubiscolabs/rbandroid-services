//! Result parcelables of the "who is running" queries.
//!
//! * `ActivityManager.RunningAppProcessInfo` (`ActivityManager.java:4315`): the Java class copies itself into the AIDL
//!   structured parcelable `android.app.RunningAppProcessInfo` (`RunningAppProcessInfo.aidl`) and writes *that*:
//!   int32 size (from the size word), `String16 processName, int pid, int uid, String16[]? pkgList, String16[]? pkgDeps,
//!   int flags, int lastTrimLevel, int importance, int lru, int importanceReasonCode, int importanceReasonPid,
//!   String16? importanceReasonComponent (flattenToString), int importanceReasonImportance, int processState,
//!   boolean isFocused, long lastActivityTime`.
//! * `ActivityManager.RunningServiceInfo` (`ActivityManager.java:3373`): `ComponentName.writeToParcel(service)` (null = single -1),
//!   int pid, int uid, String16 process, int foreground, long activeSince, int started, int clientCount, int crashCount,
//!   long lastActivityTime, long restarting, int flags, String16 clientPackage, int clientLabel.
//! * `ActivityManager.ProcessErrorStateInfo` (`:3869`): int condition, String16 processName, int pid, int uid, String16 tag,
//!   shortMsg, longMsg, stackTrace.
//! * `ActivityManager.MemoryInfo` (`:3653`): long advertisedMem, availMem, freeMem, totalMem, threshold; int lowMemory;
//!   long hiddenAppThreshold, secondaryServerThreshold, visibleAppThreshold, foregroundAppThreshold. (`freeMem` is a
//!   `@FlaggedApi(get_free_memory)` field but is always written: no layout branch.)
//! * `Debug.MemoryInfo` (`os/Debug.java:923`): 27 int32 (dalvik*9, native*9, other*9 in the order of the source: pss, swappablePss, rss,
//!   privateDirty, sharedDirty, privateClean, sharedClean, swappedOut, swappedOutPss; but `hasSwappedOutPss` sits between
//!   `otherSwappedOut` and `otherSwappedOutPss`), then `writeIntArray(otherStats)` (288 ints).
//! * `WaitResult` (`WaitResult.java:96`): int result, int timeout, ComponentName static form, long totalTime, int launchState.
//!
//! AIDL return conventions used by the service (`aidl_to_java`): `List<Parcelable>` = `writeTypedList` (N, then marker 1 + body),
//! `Parcelable[]` = `writeTypedArray` (same), `out Parcelable` = int32 1 + `writeToParcel` after the return value.

use rbbinder::{PResult, Parcel, Parcelable};
use rbabi_intent::ComponentName;

fn read_opt_str(p: &mut Parcel) -> PResult<Option<String>> {
    p.read_string16()
}

// ---- RunningAppProcessInfo -----------------------------------------------------------------

/// `RunningAppProcessInfo.FLAG_*` and `IMPORTANCE_*` (AIDL consts).
pub mod running_app {
    pub const FLAG_CANT_SAVE_STATE: i32 = 1 << 0;
    pub const FLAG_PERSISTENT: i32 = 1 << 1;
    pub const FLAG_HAS_ACTIVITIES: i32 = 1 << 2;
    pub const IMPORTANCE_FOREGROUND: i32 = 100;
    pub const IMPORTANCE_FOREGROUND_SERVICE: i32 = 125;
    pub const IMPORTANCE_VISIBLE: i32 = 200;
    pub const IMPORTANCE_PERCEPTIBLE: i32 = 230;
    pub const IMPORTANCE_SERVICE: i32 = 300;
    pub const IMPORTANCE_TOP_SLEEPING: i32 = 325;
    pub const IMPORTANCE_CANT_SAVE_STATE: i32 = 350;
    pub const IMPORTANCE_CACHED: i32 = 400;
    pub const IMPORTANCE_GONE: i32 = 1000;
    pub const REASON_UNKNOWN: i32 = 0;
    pub const REASON_PROVIDER_IN_USE: i32 = 1;
    pub const REASON_SERVICE_IN_USE: i32 = 2;
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunningAppProcessInfo {
    pub process_name: String,
    pub pid: i32,
    pub uid: i32,
    pub pkg_list: Option<Vec<String>>,
    pub pkg_deps: Option<Vec<String>>,
    pub flags: i32,
    pub last_trim_level: i32,
    pub importance: i32,
    pub lru: i32,
    pub importance_reason_code: i32,
    pub importance_reason_pid: i32,
    /// `ComponentName.flattenToString()`.
    pub importance_reason_component: Option<String>,
    pub importance_reason_importance: i32,
    pub process_state: i32,
    pub is_focused: bool,
    pub last_activity_time: i64,
}

fn write_opt_strs(p: &mut Parcel, v: &Option<Vec<String>>) {
    let v: Option<Vec<Option<String>>> = v.as_ref().map(|v| v.iter().cloned().map(Some).collect());
    p.write_string_array(v.as_deref());
}

fn read_opt_strs(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    Ok(p.read_string_array()?.map(|v| v.into_iter().map(|s| s.unwrap_or_default()).collect()))
}

impl Parcelable for RunningAppProcessInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let start = p.begin_parcelable();
        p.write_str16(&self.process_name);
        p.write_i32(self.pid);
        p.write_i32(self.uid);
        write_opt_strs(p, &self.pkg_list);
        write_opt_strs(p, &self.pkg_deps);
        p.write_i32(self.flags);
        p.write_i32(self.last_trim_level);
        p.write_i32(self.importance);
        p.write_i32(self.lru);
        p.write_i32(self.importance_reason_code);
        p.write_i32(self.importance_reason_pid);
        p.write_string16(self.importance_reason_component.as_deref());
        p.write_i32(self.importance_reason_importance);
        p.write_i32(self.process_state);
        p.write_bool(self.is_focused);
        p.write_i64(self.last_activity_time);
        p.end_parcelable(start);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let end = p.read_parcelable_end()?;
        let mut r = RunningAppProcessInfo::default();
        macro_rules! more {
            () => {
                end.map(|e| p.data_position() < e).unwrap_or(true)
            };
        }
        r.process_name = p.read_string16()?.unwrap_or_default();
        if more!() { r.pid = p.read_i32()?; }
        if more!() { r.uid = p.read_i32()?; }
        if more!() { r.pkg_list = read_opt_strs(p)?; }
        if more!() { r.pkg_deps = read_opt_strs(p)?; }
        if more!() { r.flags = p.read_i32()?; }
        if more!() { r.last_trim_level = p.read_i32()?; }
        if more!() { r.importance = p.read_i32()?; }
        if more!() { r.lru = p.read_i32()?; }
        if more!() { r.importance_reason_code = p.read_i32()?; }
        if more!() { r.importance_reason_pid = p.read_i32()?; }
        if more!() { r.importance_reason_component = read_opt_str(p)?; }
        if more!() { r.importance_reason_importance = p.read_i32()?; }
        if more!() { r.process_state = p.read_i32()?; }
        if more!() { r.is_focused = p.read_bool()?; }
        if more!() { r.last_activity_time = p.read_i64()?; }
        if let Some(e) = end {
            p.skip_to(e)?;
        }
        Ok(r)
    }
}

// ---- RunningServiceInfo ----------------------------------------------------------------------

pub mod running_service {
    pub const FLAG_STARTED: i32 = 1 << 0;
    pub const FLAG_FOREGROUND: i32 = 1 << 1;
    pub const FLAG_SYSTEM_PROCESS: i32 = 1 << 2;
    pub const FLAG_PERSISTENT_PROCESS: i32 = 1 << 3;
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunningServiceInfo {
    pub service: Option<ComponentName>,
    pub pid: i32,
    pub uid: i32,
    pub process: Option<String>,
    pub foreground: bool,
    pub active_since: i64,
    pub started: bool,
    pub client_count: i32,
    pub crash_count: i32,
    pub last_activity_time: i64,
    pub restarting: i64,
    pub flags: i32,
    pub client_package: Option<String>,
    pub client_label: i32,
}

impl Parcelable for RunningServiceInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        ComponentName::write_nullable(p, self.service.as_ref());
        p.write_i32(self.pid);
        p.write_i32(self.uid);
        p.write_string16(self.process.as_deref());
        p.write_bool(self.foreground);
        p.write_i64(self.active_since);
        p.write_bool(self.started);
        p.write_i32(self.client_count);
        p.write_i32(self.crash_count);
        p.write_i64(self.last_activity_time);
        p.write_i64(self.restarting);
        p.write_i32(self.flags);
        p.write_string16(self.client_package.as_deref());
        p.write_i32(self.client_label);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(RunningServiceInfo {
            service: ComponentName::read_nullable(p)?,
            pid: p.read_i32()?,
            uid: p.read_i32()?,
            process: p.read_string16()?,
            foreground: p.read_i32()? != 0,
            active_since: p.read_i64()?,
            started: p.read_i32()? != 0,
            client_count: p.read_i32()?,
            crash_count: p.read_i32()?,
            last_activity_time: p.read_i64()?,
            restarting: p.read_i64()?,
            flags: p.read_i32()?,
            client_package: p.read_string16()?,
            client_label: p.read_i32()?,
        })
    }
}

// ---- ProcessErrorStateInfo ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProcessErrorStateInfo {
    pub condition: i32,
    pub process_name: Option<String>,
    pub pid: i32,
    pub uid: i32,
    pub tag: Option<String>,
    pub short_msg: Option<String>,
    pub long_msg: Option<String>,
    pub stack_trace: Option<String>,
}

pub const NO_ERROR: i32 = 0;
pub const CRASHED: i32 = 1;
pub const NOT_RESPONDING: i32 = 2;

impl Parcelable for ProcessErrorStateInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.condition);
        p.write_string16(self.process_name.as_deref());
        p.write_i32(self.pid);
        p.write_i32(self.uid);
        p.write_string16(self.tag.as_deref());
        p.write_string16(self.short_msg.as_deref());
        p.write_string16(self.long_msg.as_deref());
        p.write_string16(self.stack_trace.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ProcessErrorStateInfo {
            condition: p.read_i32()?,
            process_name: p.read_string16()?,
            pid: p.read_i32()?,
            uid: p.read_i32()?,
            tag: p.read_string16()?,
            short_msg: p.read_string16()?,
            long_msg: p.read_string16()?,
            stack_trace: p.read_string16()?,
        })
    }
}

// ---- ActivityManager.MemoryInfo ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemoryInfo {
    pub advertised_mem: i64,
    pub avail_mem: i64,
    pub free_mem: i64,
    pub total_mem: i64,
    pub threshold: i64,
    pub low_memory: bool,
    pub hidden_app_threshold: i64,
    pub secondary_server_threshold: i64,
    pub visible_app_threshold: i64,
    pub foreground_app_threshold: i64,
}

impl Parcelable for MemoryInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.advertised_mem);
        p.write_i64(self.avail_mem);
        p.write_i64(self.free_mem);
        p.write_i64(self.total_mem);
        p.write_i64(self.threshold);
        p.write_bool(self.low_memory);
        p.write_i64(self.hidden_app_threshold);
        p.write_i64(self.secondary_server_threshold);
        p.write_i64(self.visible_app_threshold);
        p.write_i64(self.foreground_app_threshold);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(MemoryInfo {
            advertised_mem: p.read_i64()?,
            avail_mem: p.read_i64()?,
            free_mem: p.read_i64()?,
            total_mem: p.read_i64()?,
            threshold: p.read_i64()?,
            low_memory: p.read_i32()? != 0,
            hidden_app_threshold: p.read_i64()?,
            secondary_server_threshold: p.read_i64()?,
            visible_app_threshold: p.read_i64()?,
            foreground_app_threshold: p.read_i64()?,
        })
    }
}

// ---- Debug.MemoryInfo ---------------------------------------------------------------------------

/// `Debug.MemoryInfo.otherStats.length`: `(NUM_OTHER_STATS 17 + NUM_DVK_STATS 15) * NUM_CATEGORIES 9`.
pub const DEBUG_MEMORY_OTHER_STATS_LEN: usize = (17 + 15) * 9;

#[derive(Debug, Clone, PartialEq)]
pub struct DebugMemoryInfo {
    /// dalvik, native, other: each `[pss, swappablePss, rss, privateDirty, sharedDirty, privateClean, sharedClean, swappedOut, swappedOutPss]`.
    pub dalvik: [i32; 9],
    pub native: [i32; 9],
    pub other: [i32; 9],
    pub has_swapped_out_pss: bool,
    pub other_stats: Vec<i32>,
}

impl Default for DebugMemoryInfo {
    fn default() -> Self {
        DebugMemoryInfo {
            dalvik: [0; 9],
            native: [0; 9],
            other: [0; 9],
            has_swapped_out_pss: false,
            other_stats: vec![0; DEBUG_MEMORY_OTHER_STATS_LEN],
        }
    }
}

impl Parcelable for DebugMemoryInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        for v in self.dalvik.iter().chain(self.native.iter()) {
            p.write_i32(*v);
        }
        // other: pss .. swappedOut (8), then hasSwappedOutPss, then otherSwappedOutPss (Debug.java:946-949)
        for v in &self.other[..8] {
            p.write_i32(*v);
        }
        p.write_bool(self.has_swapped_out_pss);
        p.write_i32(self.other[8]);
        p.write_i32_array(Some(&self.other_stats));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut m = DebugMemoryInfo::default();
        for i in 0..9 {
            m.dalvik[i] = p.read_i32()?;
        }
        for i in 0..9 {
            m.native[i] = p.read_i32()?;
        }
        for i in 0..8 {
            m.other[i] = p.read_i32()?;
        }
        m.has_swapped_out_pss = p.read_i32()? != 0;
        m.other[8] = p.read_i32()?;
        m.other_stats = p.read_i32_array()?.unwrap_or_default();
        Ok(m)
    }
}

// ---- WaitResult ----------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaitResult {
    pub result: i32,
    pub timeout: bool,
    pub who: Option<ComponentName>,
    pub total_time: i64,
    pub launch_state: i32,
}

pub const LAUNCH_STATE_UNKNOWN: i32 = 0;
pub const LAUNCH_STATE_COLD: i32 = 1;
pub const LAUNCH_STATE_WARM: i32 = 2;
pub const LAUNCH_STATE_HOT: i32 = 3;
pub const LAUNCH_STATE_RELAUNCH: i32 = 4;

impl Parcelable for WaitResult {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.result);
        p.write_bool(self.timeout);
        ComponentName::write_nullable(p, self.who.as_ref());
        p.write_i64(self.total_time);
        p.write_i32(self.launch_state);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(WaitResult {
            result: p.read_i32()?,
            timeout: p.read_i32()? != 0,
            who: ComponentName::read_nullable(p)?,
            total_time: p.read_i64()?,
            launch_state: p.read_i32()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::parcelable::{read_typed_list, write_typed_list};

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    fn running_app_process_info_golden() {
        // RunningAppProcessInfo.aidl field order; structured parcelable = size word + fields.
        let r = RunningAppProcessInfo {
            process_name: "a".into(),
            pid: 10,
            uid: 10001,
            pkg_list: Some(vec!["a".into()]),
            pkg_deps: None,
            flags: 4,
            last_trim_level: 0,
            importance: 100,
            lru: 3,
            importance_reason_code: 0,
            importance_reason_pid: 0,
            importance_reason_component: None,
            importance_reason_importance: 0,
            process_state: 2,
            is_focused: true,
            last_activity_time: 0x1_0000_0002,
        };
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        let w = words(&p);
        // size word counts everything from itself
        assert_eq!(w[0] as usize, p.data_size());
        // String16 "a": len 1, 'a', NUL, pad -> 2 words
        assert_eq!(&w[1..3], &[1, 0x61]);
        assert_eq!(&w[3..5], &[10, 10001]);
        // pkgList: count 1 + String16 "a"(2 words)
        assert_eq!(&w[5..8], &[1, 1, 0x61]);
        // pkgDeps null
        assert_eq!(w[8], -1);
        assert_eq!(&w[9..15], &[4, 0, 100, 3, 0, 0]);
        // importanceReasonComponent null string
        assert_eq!(w[15], -1);
        assert_eq!(&w[16..19], &[0, 2, 1]);
        assert_eq!(&w[19..21], &[2, 1]); // long little endian
        assert_eq!(w.len(), 21);
        p.rewind();
        assert_eq!(RunningAppProcessInfo::read_from_parcel(&mut p).unwrap(), r);
    }

    #[test]
    fn running_app_process_list_is_a_typed_list() {
        let r = RunningAppProcessInfo { process_name: "p".into(), ..Default::default() };
        let mut p = Parcel::new();
        write_typed_list(&mut p, Some(&[r.clone(), r.clone()]));
        let w = words(&p);
        assert_eq!(w[0], 2);
        assert_eq!(w[1], 1);
        p.rewind();
        assert_eq!(read_typed_list::<RunningAppProcessInfo>(&mut p).unwrap().unwrap().len(), 2);
    }

    #[test]
    fn running_service_info_golden() {
        let r = RunningServiceInfo {
            service: Some(ComponentName::new("p", "p.S")),
            pid: 1,
            uid: 2,
            process: Some("p".into()),
            foreground: true,
            active_since: 5,
            started: true,
            client_count: 3,
            crash_count: 4,
            last_activity_time: 6,
            restarting: 0,
            flags: 3,
            client_package: None,
            client_label: 9,
        };
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        let w = words(&p);
        // ComponentName: String16 "p" (2 words) + String16 "p.S" (len 3, 'p' '.', 'S' NUL = 3 words)
        assert_eq!(&w[0..2], &[1, 0x70]);
        assert_eq!(w[2], 3);
        // pid, uid
        assert_eq!(&w[5..7], &[1, 2]);
        // 4 + 2 + 2 + ... total: 2+3 + 2 + 2(process) + 1 + 2 + 1 + 1 + 1 + 2 + 2 + 1 + 1(null) + 1
        assert_eq!(w.len(), 5 + 2 + 2 + 1 + 2 + 1 + 1 + 1 + 2 + 2 + 1 + 1 + 1);
        p.rewind();
        assert_eq!(RunningServiceInfo::read_from_parcel(&mut p).unwrap(), r);
        // null service is one -1
        let mut q = Parcel::new();
        RunningServiceInfo::default().write_to_parcel(&mut q);
        assert_eq!(words(&q)[0], -1);
    }

    #[test]
    fn memory_info_is_88_bytes() {
        let m = MemoryInfo { total_mem: 8, low_memory: true, ..Default::default() };
        let mut p = Parcel::new();
        m.write_to_parcel(&mut p);
        // 9 longs + 1 int
        assert_eq!(p.data_size(), 9 * 8 + 4);
        p.rewind();
        assert_eq!(MemoryInfo::read_from_parcel(&mut p).unwrap(), m);
    }

    #[test]
    fn debug_memory_info_layout() {
        let mut m = DebugMemoryInfo::default();
        m.other[7] = 77;
        m.has_swapped_out_pss = true;
        m.other[8] = 88;
        let mut p = Parcel::new();
        m.write_to_parcel(&mut p);
        let w = words(&p);
        // 27 ints + 1 (hasSwappedOutPss counted in 27+1) ... other(8) + flag + other[8]
        assert_eq!(w.len(), 9 + 9 + 8 + 1 + 1 + 1 + DEBUG_MEMORY_OTHER_STATS_LEN);
        assert_eq!(w[18 + 7], 77);
        assert_eq!(w[18 + 8], 1);
        assert_eq!(w[18 + 9], 88);
        assert_eq!(w[18 + 10], DEBUG_MEMORY_OTHER_STATS_LEN as i32);
        p.rewind();
        assert_eq!(DebugMemoryInfo::read_from_parcel(&mut p).unwrap(), m);
    }

    #[test]
    fn wait_result_and_error_state_round_trip() {
        let w = WaitResult { result: 0, timeout: false, who: Some(ComponentName::new("a", "a.B")), total_time: 12, launch_state: LAUNCH_STATE_COLD };
        let mut p = Parcel::new();
        w.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(WaitResult::read_from_parcel(&mut p).unwrap(), w);
        let mut q = Parcel::new();
        WaitResult::default().write_to_parcel(&mut q);
        assert_eq!(words(&q)[2], -1); // null who
        let e = ProcessErrorStateInfo { condition: CRASHED, process_name: Some("x".into()), pid: 1, uid: 2, tag: None, short_msg: Some("s".into()), long_msg: None, stack_trace: None };
        let mut p = Parcel::new();
        e.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(ProcessErrorStateInfo::read_from_parcel(&mut p).unwrap(), e);
    }
}

// ---- UserInfo ---------------------------------------------------------------------------------------

/// `android.content.pm.UserInfo` (`content/pm/UserInfo.java:626`): int id, String8 name, String8 iconPath, int flags,
/// String8 userType, int serialNumber, long creationTime, long lastLoggedInTime, String8 lastLoggedInFingerprint,
/// boolean partial, boolean preCreated, int profileGroupId, boolean guestToRemove, int restrictedProfileParentId,
/// int profileBadge. (No aconfig branch: the `@FlaggedApi` constants do not change the layout.)
#[derive(Debug, Clone, PartialEq)]
pub struct UserInfo {
    pub id: i32,
    pub name: Option<String>,
    pub icon_path: Option<String>,
    pub flags: i32,
    pub user_type: Option<String>,
    pub serial_number: i32,
    pub creation_time: i64,
    pub last_logged_in_time: i64,
    pub last_logged_in_fingerprint: Option<String>,
    pub partial: bool,
    pub pre_created: bool,
    pub profile_group_id: i32,
    pub guest_to_remove: bool,
    pub restricted_profile_parent_id: i32,
    pub profile_badge: i32,
}

impl UserInfo {
    pub const FLAG_PRIMARY: i32 = 0x1;
    pub const FLAG_ADMIN: i32 = 0x2;
    pub const FLAG_INITIALIZED: i32 = 0x10;
    pub const FLAG_FULL: i32 = 0x400;
    pub const FLAG_SYSTEM: i32 = 0x800;
    pub const NO_PROFILE_GROUP_ID: i32 = -10000;

    /// The device's only user, user 0 (`UserManager.USER_TYPE_FULL_SYSTEM`).
    pub fn system_user() -> Self {
        UserInfo {
            id: 0,
            name: Some("Owner".into()),
            icon_path: None,
            flags: Self::FLAG_PRIMARY | Self::FLAG_ADMIN | Self::FLAG_INITIALIZED | Self::FLAG_FULL | Self::FLAG_SYSTEM,
            user_type: Some("android.os.usertype.full.SYSTEM".into()),
            serial_number: 0,
            creation_time: 0,
            last_logged_in_time: 0,
            last_logged_in_fingerprint: None,
            partial: false,
            pre_created: false,
            profile_group_id: 0,
            guest_to_remove: false,
            restricted_profile_parent_id: Self::NO_PROFILE_GROUP_ID,
            profile_badge: 0,
        }
    }
}

impl Parcelable for UserInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.id);
        p.write_string8(self.name.as_deref());
        p.write_string8(self.icon_path.as_deref());
        p.write_i32(self.flags);
        p.write_string8(self.user_type.as_deref());
        p.write_i32(self.serial_number);
        p.write_i64(self.creation_time);
        p.write_i64(self.last_logged_in_time);
        p.write_string8(self.last_logged_in_fingerprint.as_deref());
        p.write_bool(self.partial);
        p.write_bool(self.pre_created);
        p.write_i32(self.profile_group_id);
        p.write_bool(self.guest_to_remove);
        p.write_i32(self.restricted_profile_parent_id);
        p.write_i32(self.profile_badge);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(UserInfo {
            id: p.read_i32()?,
            name: p.read_string8()?,
            icon_path: p.read_string8()?,
            flags: p.read_i32()?,
            user_type: p.read_string8()?,
            serial_number: p.read_i32()?,
            creation_time: p.read_i64()?,
            last_logged_in_time: p.read_i64()?,
            last_logged_in_fingerprint: p.read_string8()?,
            partial: p.read_i32()? != 0,
            pre_created: p.read_i32()? != 0,
            profile_group_id: p.read_i32()?,
            guest_to_remove: p.read_i32()? != 0,
            restricted_profile_parent_id: p.read_i32()?,
            profile_badge: p.read_i32()?,
        })
    }
}

#[cfg(test)]
mod user_tests {
    use super::*;

    #[test]
    fn user_info_golden_and_round_trip() {
        let u = UserInfo::system_user();
        let mut p = Parcel::new();
        u.write_to_parcel(&mut p);
        let w: Vec<i32> = p.data().chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(w[0], 0); // id
        assert_eq!(w[1], 5); // "Owner" as String8: 5 bytes
        assert_eq!(&p.data()[8..13], b"Owner");
        assert_eq!(w[4], -1); // iconPath null (String8): "Owner" + NUL pads to 2 words
        assert_eq!(w[5], 0x1 | 0x2 | 0x10 | 0x400 | 0x800);
        p.rewind();
        assert_eq!(UserInfo::read_from_parcel(&mut p).unwrap(), u);
    }
}
