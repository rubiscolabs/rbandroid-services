//! `android.app.ApplicationErrorReport` and its parts (`core/java/android/app/ApplicationErrorReport.java`).
//!
//! * `CrashInfo.writeToParcel` (:447) / `CrashInfo(Parcel)` (:432): String16 exceptionHandlerClassName,
//!   exceptionClassName, exceptionMessage, throwFileName, throwClassName, throwMethodName; int throwLineNumber;
//!   String16 stackTrace, crashTag. `ParcelableCrashInfo` (:491) adds only `describeContents`/`CREATOR`:
//!   same bytes (it is the `handleApplicationCrash` / `handleApplicationWtf` argument, a typed object).
//! * `AnrInfo` (:564): String16 activity, cause, info. `BatteryInfo` (:624): int usagePercent, long durationMicros,
//!   String16 usageDetails, checkinDetails. `RunningServiceInfo` (:673): long durationMillis, String16 serviceDetails.
//! * `ApplicationErrorReport.writeToParcel` (:233): int type, String16 packageName, installerPackageName,
//!   processName, long time, int systemApp, int `crashInfo != null`, then by `type`: `TYPE_CRASH` (1) the crash info
//!   (only if present), `TYPE_ANR` (2) AnrInfo, `TYPE_BATTERY` (3) BatteryInfo, `TYPE_RUNNING_SERVICE` (5)
//!   RunningServiceInfo (`TYPE_NONE` = 0 writes nothing more).
//!
//! No aconfig-gated branch in any of these.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CrashInfo {
    pub exception_handler_class_name: Option<String>,
    pub exception_class_name: Option<String>,
    pub exception_message: Option<String>,
    pub throw_file_name: Option<String>,
    pub throw_class_name: Option<String>,
    pub throw_method_name: Option<String>,
    pub throw_line_number: i32,
    pub stack_trace: Option<String>,
    pub crash_tag: Option<String>,
}

impl Parcelable for CrashInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.exception_handler_class_name.as_deref());
        p.write_string16(self.exception_class_name.as_deref());
        p.write_string16(self.exception_message.as_deref());
        p.write_string16(self.throw_file_name.as_deref());
        p.write_string16(self.throw_class_name.as_deref());
        p.write_string16(self.throw_method_name.as_deref());
        p.write_i32(self.throw_line_number);
        p.write_string16(self.stack_trace.as_deref());
        p.write_string16(self.crash_tag.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(CrashInfo {
            exception_handler_class_name: p.read_string16()?,
            exception_class_name: p.read_string16()?,
            exception_message: p.read_string16()?,
            throw_file_name: p.read_string16()?,
            throw_class_name: p.read_string16()?,
            throw_method_name: p.read_string16()?,
            throw_line_number: p.read_i32()?,
            stack_trace: p.read_string16()?,
            crash_tag: p.read_string16()?,
        })
    }
}

impl CrashInfo {
    /// `AppErrors`' short message for a crash (`shortMsg = exceptionClassName + ": " + exceptionMessage`).
    pub fn short_message(&self) -> String {
        let cls = self.exception_class_name.clone().unwrap_or_default();
        match &self.exception_message {
            Some(m) if !m.is_empty() => format!("{cls}: {m}"),
            _ => cls,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnrInfo {
    pub activity: Option<String>,
    pub cause: Option<String>,
    pub info: Option<String>,
}

impl Parcelable for AnrInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.activity.as_deref());
        p.write_string16(self.cause.as_deref());
        p.write_string16(self.info.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(AnrInfo { activity: p.read_string16()?, cause: p.read_string16()?, info: p.read_string16()? })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BatteryInfo {
    pub usage_percent: i32,
    pub duration_micros: i64,
    pub usage_details: Option<String>,
    pub checkin_details: Option<String>,
}

impl Parcelable for BatteryInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.usage_percent);
        p.write_i64(self.duration_micros);
        p.write_string16(self.usage_details.as_deref());
        p.write_string16(self.checkin_details.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(BatteryInfo {
            usage_percent: p.read_i32()?,
            duration_micros: p.read_i64()?,
            usage_details: p.read_string16()?,
            checkin_details: p.read_string16()?,
        })
    }
}

/// `ApplicationErrorReport.RunningServiceInfo`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ErrorRunningServiceInfo {
    pub duration_millis: i64,
    pub service_details: Option<String>,
}

impl Parcelable for ErrorRunningServiceInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.duration_millis);
        p.write_string16(self.service_details.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ErrorRunningServiceInfo { duration_millis: p.read_i64()?, service_details: p.read_string16()? })
    }
}

/// `ApplicationErrorReport.type` and the detail that goes with it.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum ErrorReportKind {
    #[default]
    None,
    Crash(Option<CrashInfo>),
    Anr(AnrInfo),
    Battery(BatteryInfo),
    RunningService(ErrorRunningServiceInfo),
}

impl ErrorReportKind {
    pub fn type_id(&self) -> i32 {
        match self {
            ErrorReportKind::None => 0,
            ErrorReportKind::Crash(_) => 1,
            ErrorReportKind::Anr(_) => 2,
            ErrorReportKind::Battery(_) => 3,
            ErrorReportKind::RunningService(_) => 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApplicationErrorReport {
    pub package_name: Option<String>,
    pub installer_package_name: Option<String>,
    pub process_name: Option<String>,
    pub time: i64,
    pub system_app: bool,
    pub kind: ErrorReportKind,
}

impl Parcelable for ApplicationErrorReport {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.kind.type_id());
        p.write_string16(self.package_name.as_deref());
        p.write_string16(self.installer_package_name.as_deref());
        p.write_string16(self.process_name.as_deref());
        p.write_i64(self.time);
        p.write_bool(self.system_app);
        p.write_bool(matches!(self.kind, ErrorReportKind::Crash(Some(_))));
        match &self.kind {
            ErrorReportKind::None => {}
            ErrorReportKind::Crash(c) => {
                if let Some(c) = c {
                    c.write_to_parcel(p);
                }
            }
            ErrorReportKind::Anr(a) => a.write_to_parcel(p),
            ErrorReportKind::Battery(b) => b.write_to_parcel(p),
            ErrorReportKind::RunningService(r) => r.write_to_parcel(p),
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let ty = p.read_i32()?;
        let package_name = p.read_string16()?;
        let installer_package_name = p.read_string16()?;
        let process_name = p.read_string16()?;
        let time = p.read_i64()?;
        let system_app = p.read_i32()? == 1;
        let has_crash = p.read_i32()? == 1;
        let kind = match ty {
            0 => ErrorReportKind::None,
            1 => ErrorReportKind::Crash(if has_crash { Some(CrashInfo::read_from_parcel(p)?) } else { None }),
            2 => ErrorReportKind::Anr(AnrInfo::read_from_parcel(p)?),
            3 => ErrorReportKind::Battery(BatteryInfo::read_from_parcel(p)?),
            5 => ErrorReportKind::RunningService(ErrorRunningServiceInfo::read_from_parcel(p)?),
            _ => return Err(BAD_VALUE),
        };
        Ok(ApplicationErrorReport { package_name, installer_package_name, process_name, time, system_app, kind })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    fn crash_info_golden_and_short_message() {
        let c = CrashInfo {
            exception_handler_class_name: None,
            exception_class_name: Some("java.lang.Error".into()),
            exception_message: Some("m".into()),
            throw_file_name: Some("F.java".into()),
            throw_class_name: None,
            throw_method_name: None,
            throw_line_number: 42,
            stack_trace: Some("trace".into()),
            crash_tag: None,
        };
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        let w = words(&p);
        assert_eq!(w[0], -1, "null exceptionHandlerClassName");
        assert_eq!(w[1], 15, "String16 length of java.lang.Error");
        // 9 fields: 1 + (1+8+... ) just check the int line number sits after 6 strings
        p.rewind();
        let back = CrashInfo::read_from_parcel(&mut p).unwrap();
        assert_eq!(back, c);
        assert_eq!(c.short_message(), "java.lang.Error: m");
        // line number after the six strings: null(1) + "java.lang.Error"(1 + 8) + "m"(2) + "F.java"(1 + 4) + null(1) + null(1)
        let pos = 1 + 9 + 2 + 5 + 1 + 1;
        assert_eq!(w[pos], 42);
    }

    #[test]
    fn report_layouts_by_type() {
        let mut r = ApplicationErrorReport { package_name: Some("p".into()), time: 5, ..Default::default() };
        r.kind = ErrorReportKind::Anr(AnrInfo { activity: Some("a".into()), cause: None, info: None });
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        let w = words(&p);
        assert_eq!(w[0], 2);
        // type, "p"(2), null, null, time(2), systemApp, hasCrashInfo == 0 for an ANR report
        assert_eq!(w[1 + 2 + 1 + 1 + 2 + 1], 0);
        p.rewind();
        assert_eq!(ApplicationErrorReport::read_from_parcel(&mut p).unwrap(), r);

        for kind in [
            ErrorReportKind::None,
            ErrorReportKind::Crash(None),
            ErrorReportKind::Crash(Some(CrashInfo { throw_line_number: 3, ..Default::default() })),
            ErrorReportKind::Battery(BatteryInfo { usage_percent: 9, duration_micros: 7, usage_details: Some("u".into()), checkin_details: None }),
            ErrorReportKind::RunningService(ErrorRunningServiceInfo { duration_millis: 11, service_details: Some("d".into()) }),
        ] {
            let r = ApplicationErrorReport { kind, ..Default::default() };
            let mut p = Parcel::new();
            r.write_to_parcel(&mut p);
            p.rewind();
            assert_eq!(ApplicationErrorReport::read_from_parcel(&mut p).unwrap(), r);
        }
        // type ids (ApplicationErrorReport.java:62-92)
        assert_eq!(ErrorReportKind::RunningService(Default::default()).type_id(), 5);
        assert_eq!(ErrorReportKind::Battery(Default::default()).type_id(), 3);
    }
}
