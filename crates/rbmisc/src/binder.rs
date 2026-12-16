//! The binder surface of the cores: for each AIDL interface a table of **every method** (in
//! declaration order, hence transaction code = `FIRST_CALL_TRANSACTION + index`) and what the
//! adapter must answer: call a core function (`Answer::Core`) or give a canned reply
//! (`Answer::Stub`).
//!
//! The data (`binder_data.rs`) is generated from the Android 16 QPR2 AIDL files in
//! `android/src` (see `docs/core/rbmisc.md`); the types and lookups live here.

/// Exception a stubbed method throws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrowKind {
    ServiceSpecific(i32),
    Security,
    IllegalArgument,
    IllegalState,
    UnsupportedOperation,
}
pub use ThrowKind::*;

/// A canned reply (void methods are acknowledged with no payload).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reply {
    /// accept and ignore (`void`)
    Void,
    Bool(bool),
    Int(i32),
    Long(i64),
    Float(f32),
    /// `null` (parcelable / String / IBinder)
    Null,
    /// an empty `List<>` / empty `ParceledListSlice`
    EmptyList,
    /// an empty array (`int[]`, `String[]`, ...)
    EmptyArray,
    /// an empty `Bundle`
    EmptyBundle,
    /// a list holding only `UserHandle(0)`
    SingleUserHandleList,
    /// call `IResultReceiver.send(code, null)` on the interface's `IResultReceiver` parameter
    ResultCode(i32),
    /// throw this exception
    Throw(ThrowKind),
}

/// How the adapter answers a method.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Answer {
    /// Call the core function `module::Type::function` of this crate.
    Core(&'static str),
    Stub(Reply),
}

#[derive(Debug, Clone, Copy)]
pub struct Method {
    /// transaction code (`FIRST_CALL_TRANSACTION` = 1 + declaration index)
    pub code: u32,
    pub name: &'static str,
    /// AIDL return type text
    pub ret: &'static str,
    /// AIDL parameter list text
    pub args: &'static str,
    pub oneway: bool,
    pub answer: Answer,
}

#[derive(Debug)]
pub struct ServiceTable {
    /// AIDL interface descriptor (`Parcel.writeInterfaceToken`)
    pub descriptor: &'static str,
    /// `ServiceManager` name (`Context.*_SERVICE`) it is registered under
    pub service_name: &'static str,
    /// rbmisc module that owns the state
    pub group: &'static str,
    pub methods: &'static [Method],
}

impl ServiceTable {
    pub fn method(&self, name: &str) -> Option<&'static Method> {
        self.methods.iter().find(|m| m.name == name)
    }
    pub fn by_code(&self, code: u32) -> Option<&'static Method> {
        self.methods.get((code as usize).wrapping_sub(1))
    }
}

pub use crate::binder_data::ALL;

/// Table of an interface descriptor.
pub fn table(descriptor: &str) -> Option<&'static ServiceTable> {
    ALL.iter().copied().find(|t| t.descriptor == descriptor)
}
/// Table of a `ServiceManager` name.
pub fn table_for_service(service_name: &str) -> Option<&'static ServiceTable> {
    ALL.iter().copied().find(|t| t.service_name == service_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_table_is_well_formed() {
        assert_eq!(ALL.len(), 24);
        let mut total = 0;
        for t in ALL {
            assert!(!t.methods.is_empty(), "{}", t.descriptor);
            let mut names = BTreeSet::new();
            for (i, m) in t.methods.iter().enumerate() {
                assert_eq!(m.code as usize, i + 1, "{} codes are consecutive", t.descriptor);
                assert!(names.insert(m.name), "{}: duplicate method {}", t.descriptor, m.name);
                if let Answer::Core(p) = m.answer {
                    assert_eq!(p.split("::").count(), 3, "core path {p}");
                }
                total += 1;
            }
        }
        assert!(total > 750);
    }

    #[test]
    fn descriptors_and_service_names_are_unique() {
        let d: BTreeSet<_> = ALL.iter().map(|t| t.descriptor).collect();
        let n: BTreeSet<_> = ALL.iter().map(|t| t.service_name).collect();
        assert_eq!(d.len(), ALL.len());
        assert_eq!(n.len(), ALL.len());
    }

    #[test]
    fn lookups() {
        let pm = table("android.os.IPowerManager").unwrap();
        assert_eq!(pm.service_name, "power");
        assert_eq!(pm.method("acquireWakeLock").unwrap().answer, Answer::Core("power::PowerManagerCore::acquire_wake_lock"));
        assert_eq!(pm.method("acquireWakeLockAsync").unwrap().oneway, true);
        assert_eq!(pm.by_code(1).unwrap().name, "acquireWakeLock");
        assert!(pm.by_code(0).is_none());
        assert!(pm.by_code(10_000).is_none());
        assert_eq!(table_for_service("jobscheduler").unwrap().descriptor, "android.app.job.IJobScheduler");
        assert!(table("nope").is_none());
    }

    #[test]
    fn stub_answers_follow_the_spec() {
        let a11y = table("android.view.accessibility.IAccessibilityManager").unwrap();
        assert_eq!(a11y.method("addClient").unwrap().answer, Answer::Stub(Reply::Long(0)));
        assert_eq!(a11y.method("getEnabledAccessibilityServiceList").unwrap().answer, Answer::Stub(Reply::EmptyList));
        assert_eq!(a11y.method("getInstalledAccessibilityServiceList").unwrap().answer, Answer::Stub(Reply::EmptyList));
        assert_eq!(a11y.method("interrupt").unwrap().answer, Answer::Stub(Reply::Void));
        let af = table("android.view.autofill.IAutoFillManager").unwrap();
        assert_eq!(af.method("addClient").unwrap().answer, Answer::Stub(Reply::ResultCode(0)));
        assert_eq!(af.method("startSession").unwrap().answer, Answer::Stub(Reply::ResultCode(i32::MAX)));
        let cc = table("android.view.contentcapture.IContentCaptureManager").unwrap();
        assert_eq!(cc.method("isContentCaptureFeatureEnabled").unwrap().answer, Answer::Stub(Reply::ResultCode(2)));
        let bk = table("android.app.backup.IBackupManager").unwrap();
        assert_eq!(bk.method("isBackupEnabled").unwrap().answer, Answer::Stub(Reply::Bool(false)));
        assert_eq!(bk.method("isBackupServiceActive").unwrap().answer, Answer::Stub(Reply::Bool(false)));
        let pr = table("android.print.IPrintManager").unwrap();
        assert_eq!(pr.method("getPrintServices").unwrap().answer, Answer::Stub(Reply::EmptyList));
        let sc = table("android.content.pm.IShortcutService").unwrap();
        assert_eq!(sc.method("setDynamicShortcuts").unwrap().answer, Answer::Stub(Reply::Bool(true)));
        let wp = table("android.app.IWallpaperManager").unwrap();
        assert_eq!(wp.method("hasNamedWallpaper").unwrap().answer, Answer::Stub(Reply::Bool(false)));
        assert_eq!(wp.method("getWallpaper").unwrap().answer, Answer::Stub(Reply::Null));
        let th = table("android.os.IThermalService").unwrap();
        assert_eq!(th.method("getCurrentThermalStatus").unwrap().answer, Answer::Core("power::ThermalCore::get_current_thermal_status"));
        assert_eq!(th.method("getCurrentTemperatures").unwrap().answer, Answer::Stub(Reply::EmptyArray));
        let bs = table("com.android.internal.app.IBatteryStats").unwrap();
        assert_eq!(bs.method("noteStartWakelock").unwrap().answer, Answer::Stub(Reply::Void));
        assert_eq!(bs.method("isCharging").unwrap().answer, Answer::Core("battery::BatteryCore::is_charging"));
        let la = table("android.content.pm.ILauncherApps").unwrap();
        assert_eq!(la.method("getUserProfiles").unwrap().answer, Answer::Stub(Reply::SingleUserHandleList));
    }

    #[test]
    fn all_note_methods_of_ibatterystats_are_accepted() {
        let bs = table("com.android.internal.app.IBatteryStats").unwrap();
        let notes: Vec<_> = bs.methods.iter().filter(|m| m.name.starts_with("note")).collect();
        assert!(notes.len() > 30);
        for m in notes {
            if m.ret == "void" {
                assert_eq!(m.answer, Answer::Stub(Reply::Void), "{}", m.name);
            }
        }
    }

    #[test]
    fn core_functions_exist_in_this_crate_sources() {
        // The generator checks this too; this keeps the table honest when sources move.
        let srcs: Vec<(&str, &str)> = vec![
            ("power", include_str!("power.rs")),
            ("user", include_str!("user.rs")),
            ("alarm", include_str!("alarm.rs")),
            ("job", include_str!("job.rs")),
            ("clipboard", include_str!("clipboard.rs")),
            ("uimode", include_str!("uimode.rs")),
            ("battery", include_str!("battery.rs")),
            ("idle", include_str!("idle.rs")),
            ("role", include_str!("role.rs")),
        ];
        for t in ALL {
            for m in t.methods {
                if let Answer::Core(p) = m.answer {
                    let parts: Vec<&str> = p.split("::").collect();
                    let src = srcs.iter().find(|(n, _)| *n == parts[0]).unwrap_or_else(|| panic!("module {}", parts[0])).1;
                    assert!(src.contains(&format!("fn {}(", parts[2])) || src.contains(&format!("fn {}<", parts[2])), "{p} not found");
                    assert!(src.contains(&format!("pub struct {}", parts[1])) || src.contains(&format!("pub trait {}", parts[1])), "{} not found", parts[1]);
                }
            }
        }
    }

    #[test]
    fn role_manager_table_covers_the_aidl() {
        let r = table("android.app.role.IRoleManager").unwrap();
        assert_eq!(r.methods.len(), 30);
        assert_eq!(r.method("getBrowserRoleHolder").unwrap().answer, Answer::Core("role::RoleManagerCore::get_browser_role_holder"));
    }

    #[test]
    fn counts_of_core_vs_stub_methods() {
        let core = ALL.iter().flat_map(|t| t.methods.iter()).filter(|m| matches!(m.answer, Answer::Core(_))).count();
        assert!(core > 200);
    }
}
