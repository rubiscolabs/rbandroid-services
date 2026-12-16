//! `IApplicationThread.bindApplication` (the first call a fresh app process gets from the
//! system after `attachApplication`) and the parcelables it carries beyond the ones in
//! [`crate::components`] / [`crate::configuration`]: `AutofillOptions`, `ContentCaptureOptions`,
//! `SharedMemory`, the services map, plus the `ApplicationSharedMemory` region image.
//!
//! The method is declared in `frameworks/base/core/java/android/app/IApplicationThread.aidl`
//! (a `oneway` interface, descriptor `android.app.IApplicationThread`). The argument encoding
//! below is what the AIDL Java backend generates for each declared type; the AIDL compiler is not
//! in the source checkout, so those rules are listed in the doc as such.

use std::collections::BTreeMap;

use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::components::*;
use crate::configuration::*;
use crate::util::*;
use crate::{ApplicationInfo, RawBundle};

/// `IApplicationThread`'s interface descriptor.
pub const APPLICATION_THREAD_DESCRIPTOR: &str = "android.app.IApplicationThread";

/// Transaction code of `bindApplication`: `FIRST_CALL_TRANSACTION + 4` (it is the 5th method
/// declared in IApplicationThread.aidl: scheduleReceiver, scheduleReceiverList,
/// scheduleCreateService, scheduleStopService, bindApplication). Transaction ids are assigned by
/// the AIDL compiler in declaration order; the file declares none explicitly.
pub const TRANSACTION_BIND_APPLICATION: u32 = 5;
/// `IActivityManager.attachApplication(IApplicationThread, long startSeq)` and
/// `finishAttachApplication(long, long)` are not `oneway`; see the doc for their sequencing.
pub const IACTIVITY_MANAGER_DESCRIPTOR: &str = "android.app.IActivityManager";

// ---- AutofillOptions -----------------------------------------------------------------------

/// `android.content.AutofillOptions` (AutofillOptions.java:179, creator :196): int loggingLevel,
/// boolean compatModeEnabled, boolean augmentedAutofillEnabled, `writeArraySet(whitelisted
/// ComponentNames)` (N or -1, each `VAL_PARCELABLE`), long appDisabledExpiration, int N then N x
/// (String16 activity, long expiration) (read only when N > 0).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AutofillOptions {
    pub logging_level: i32,
    pub compat_mode_enabled: bool,
    pub augmented_autofill_enabled: bool,
    pub whitelisted_activities_for_augmented_autofill: Option<Vec<ComponentName>>,
    pub app_disabled_expiration: i64,
    pub disabled_activities: Option<Vec<(Option<String>, i64)>>,
}

impl Parcelable for AutofillOptions {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.logging_level);
        p.write_bool(self.compat_mode_enabled);
        p.write_bool(self.augmented_autofill_enabled);
        write_component_set(p, self.whitelisted_activities_for_augmented_autofill.as_deref());
        p.write_i64(self.app_disabled_expiration);
        match &self.disabled_activities {
            None => p.write_i32(0),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for (k, e) in v {
                    p.write_string16(k.as_deref());
                    p.write_i64(*e);
                }
            }
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let logging_level = p.read_i32()?;
        let compat_mode_enabled = p.read_bool()?;
        let augmented_autofill_enabled = p.read_bool()?;
        let whitelisted = read_component_set(p)?;
        let app_disabled_expiration = p.read_i64()?;
        let n = p.read_i32()?;
        let disabled_activities = if n > 0 {
            let n = check_count(p, n, 12)?;
            let mut v = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                v.push((p.read_string16()?, p.read_i64()?));
            }
            Some(v)
        } else {
            None
        };
        Ok(AutofillOptions {
            logging_level,
            compat_mode_enabled,
            augmented_autofill_enabled,
            whitelisted_activities_for_augmented_autofill: whitelisted,
            app_disabled_expiration,
            disabled_activities,
        })
    }
}

// ---- ContentCaptureOptions -----------------------------------------------------------------

/// `ContentCaptureOptions.ContentProtectionOptions` (ContentCaptureOptions.java:~470): boolean
/// enableReceiver, int bufferSize, groups (int N, each `writeStringList`) for required and
/// optional, int optionalGroupsThreshold.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContentProtectionOptions {
    pub enable_receiver: bool,
    pub buffer_size: i32,
    pub required_groups: Vec<Vec<String>>,
    pub optional_groups: Vec<Vec<String>>,
    pub optional_groups_threshold: i32,
}

fn write_groups(p: &mut Parcel, g: &[Vec<String>]) {
    p.write_i32(g.len() as i32);
    for l in g {
        p.write_i32(l.len() as i32);
        for s in l {
            p.write_str16(s);
        }
    }
}

fn read_groups(p: &mut Parcel) -> PResult<Vec<Vec<String>>> {
    let n = p.read_i32()?;
    let n = check_count(p, n.max(0), 4)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let m = p.read_i32()?;
        let m = check_count(p, m.max(0), 4)?; // -1 = nothing is read, empty list
        let mut l = Vec::with_capacity(m.min(64));
        for _ in 0..m {
            l.push(p.read_string16()?.unwrap_or_default());
        }
        out.push(l);
    }
    Ok(out)
}

/// The part of `ContentCaptureOptions` that exists unless `lite`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContentCaptureFull {
    pub max_buffer_size: i32,
    pub idle_flushing_frequency_ms: i32,
    pub text_change_flushing_frequency_ms: i32,
    pub log_history_size: i32,
    pub disable_flush_for_view_tree_appearing: bool,
    pub enable_receiver: bool,
    pub content_protection_options: ContentProtectionOptions,
    pub whitelisted_components: Option<Vec<ComponentName>>,
}

/// `android.content.ContentCaptureOptions` (ContentCaptureOptions.java:306, creator :330):
/// boolean lite, int loggingLevel, and unless lite: int maxBufferSize, idleFlushingFrequencyMs,
/// textChangeFlushingFrequencyMs, logHistorySize, boolean disableFlushForViewTreeAppearing,
/// enableReceiver, ContentProtectionOptions, `writeArraySet(whitelistedComponents)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContentCaptureOptions {
    pub logging_level: i32,
    /// `None` is the "lite" form (`new ContentCaptureOptions(loggingLevel)`).
    pub full: Option<ContentCaptureFull>,
}

impl Parcelable for ContentCaptureOptions {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.full.is_none());
        p.write_i32(self.logging_level);
        if let Some(f) = &self.full {
            p.write_i32(f.max_buffer_size);
            p.write_i32(f.idle_flushing_frequency_ms);
            p.write_i32(f.text_change_flushing_frequency_ms);
            p.write_i32(f.log_history_size);
            p.write_bool(f.disable_flush_for_view_tree_appearing);
            p.write_bool(f.enable_receiver);
            let c = &f.content_protection_options;
            p.write_bool(c.enable_receiver);
            p.write_i32(c.buffer_size);
            write_groups(p, &c.required_groups);
            write_groups(p, &c.optional_groups);
            p.write_i32(c.optional_groups_threshold);
            write_component_set(p, f.whitelisted_components.as_deref());
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let lite = p.read_bool()?;
        let logging_level = p.read_i32()?;
        if lite {
            return Ok(ContentCaptureOptions { logging_level, full: None });
        }
        let max_buffer_size = p.read_i32()?;
        let idle = p.read_i32()?;
        let text = p.read_i32()?;
        let hist = p.read_i32()?;
        let disable_flush = p.read_bool()?;
        let enable_receiver = p.read_bool()?;
        let cpo = ContentProtectionOptions {
            enable_receiver: p.read_bool()?,
            buffer_size: p.read_i32()?,
            required_groups: read_groups(p)?,
            optional_groups: read_groups(p)?,
            optional_groups_threshold: p.read_i32()?,
        };
        let whitelisted_components = read_component_set(p)?;
        Ok(ContentCaptureOptions {
            logging_level,
            full: Some(ContentCaptureFull {
                max_buffer_size,
                idle_flushing_frequency_ms: idle,
                text_change_flushing_frequency_ms: text,
                log_history_size: hist,
                disable_flush_for_view_tree_appearing: disable_flush,
                enable_receiver,
                content_protection_options: cpo,
                whitelisted_components,
            }),
        })
    }
}

// ---- SharedMemory --------------------------------------------------------------------------

/// `android.os.SharedMemory` (SharedMemory.java:292): just `writeFileDescriptor(fd)`. The
/// receiver derives the size from the descriptor (`ashmem`/memfd).
#[derive(Debug, Clone, PartialEq)]
pub struct SharedMemory(pub FdHandle);

impl Parcelable for SharedMemory {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.0.write(p).expect("duplicating the shared memory file descriptor");
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(SharedMemory(FdHandle::read(p)?))
    }
}

// ---- Bundle as an AIDL `in Bundle` ---------------------------------------------------------

/// AIDL Java writes an `in Bundle` argument with `writeTypedObject`: `int 0` for null, else
/// `int 1` followed by `Bundle.writeToParcel` (length-prefixed, see [`RawBundle`]) -- unlike
/// `Parcel.writeBundle` which writes -1 for null.
pub fn write_typed_bundle(p: &mut Parcel, b: Option<&RawBundle>) {
    match b {
        None => p.write_i32(0),
        Some(b) => {
            p.write_i32(1);
            p.write_raw(&b.0);
        }
    }
}

pub fn read_typed_bundle(p: &mut Parcel) -> PResult<Option<RawBundle>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    RawBundle::read_nullable(p)?.map(Some).ok_or(BAD_VALUE)
}

// ---- bindApplication -----------------------------------------------------------------------

/// All arguments of `IApplicationThread.bindApplication`, in declaration order.
///
/// Encoding per argument (what the AIDL Java proxy writes, after the interface token
/// `android.app.IApplicationThread`; the method is `oneway`, there is no reply):
///
/// | arg | type | wire |
/// |---|---|---|
/// | packageName | `in String` | String16 |
/// | info | `in ApplicationInfo` | typed object: int 1 + ApplicationInfo (squash marker 0, body) / int 0 |
/// | sdkSandboxClientAppVolumeUuid, sdkSandboxClientAppPackage | `in String` | String16 |
/// | isSdkInSandbox | `in boolean` | int32 |
/// | providerList | `in ProviderInfoList` | typed object (int 1 + typed list, squashed) |
/// | testName | `in ComponentName` | typed object (int 1 + String16 + String16) |
/// | profilerInfo | `in ProfilerInfo` | typed object (may carry fds) |
/// | testArguments | `in Bundle` | typed object (int 1 + Bundle.writeToParcel) / int 0 |
/// | testWatcher, uiAutomationConnection | `IInstrumentationWatcher`, `IUiAutomationConnection` | strong binder (null allowed) |
/// | debugMode | int | int32 |
/// | enableBinderTracking, trackAllocation, restrictedBackupMode, persistent | boolean | int32 |
/// | config | `in Configuration` | typed object |
/// | compatInfo | `in CompatibilityInfo` | typed object |
/// | services | `in Map` | `writeMap`: int N, N x (`writeValue(String key)`, `writeValue(IBinder)`) |
/// | coreSettings | `in Bundle` | typed object |
/// | buildSerial | `in String` | String16 |
/// | autofillOptions | `in AutofillOptions` | typed object |
/// | contentCaptureOptions | `in ContentCaptureOptions` | typed object |
/// | disabledCompatChanges, loggableCompatChanges | `in long[]` | int N (-1 null) + N x int64 |
/// | logChangeChecksToStatsD | `in boolean` | int32 |
/// | serializedSystemFontMap | `in SharedMemory` | typed object (int 1 + fd object) |
/// | applicationSharedMemoryFd | `in FileDescriptor` | fd object |
/// | startRequestedElapsedTime, startRequestedUptime | long | int64 |
#[derive(Debug, Clone)]
pub struct BindApplicationArgs {
    pub package_name: Option<String>,
    pub info: Option<ApplicationInfo>,
    pub sdk_sandbox_client_app_volume_uuid: Option<String>,
    pub sdk_sandbox_client_app_package: Option<String>,
    pub is_sdk_in_sandbox: bool,
    pub provider_list: Option<ProviderInfoList>,
    pub test_name: Option<ComponentName>,
    pub profiler_info: Option<ProfilerInfo>,
    pub test_arguments: Option<RawBundle>,
    pub test_watcher: Option<SpIBinder>,
    pub ui_automation_connection: Option<SpIBinder>,
    pub debug_mode: i32,
    pub enable_binder_tracking: bool,
    pub track_allocation: bool,
    pub restricted_backup_mode: bool,
    pub persistent: bool,
    pub config: Option<Configuration>,
    pub compat_info: Option<CompatibilityInfo>,
    /// `Map services`: name -> binder (a value may be null: "AM just passed in a null service").
    pub services: Option<Vec<(String, Option<SpIBinder>)>>,
    pub core_settings: Option<RawBundle>,
    pub build_serial: Option<String>,
    pub autofill_options: Option<AutofillOptions>,
    pub content_capture_options: Option<ContentCaptureOptions>,
    pub disabled_compat_changes: Option<Vec<i64>>,
    pub loggable_compat_changes: Option<Vec<i64>>,
    pub log_change_checks_to_stats_d: bool,
    pub serialized_system_font_map: Option<SharedMemory>,
    pub application_shared_memory_fd: Option<FdHandle>,
    pub start_requested_elapsed_time: i64,
    pub start_requested_uptime: i64,
}

impl BindApplicationArgs {
    /// The usual arguments for a plain, non-instrumented app on a phone: no providers, test
    /// stuff or profiler, `Build.UNKNOWN` serial, empty core settings, no services.
    pub fn for_app(
        process_name: &str,
        info: ApplicationInfo,
        config: Configuration,
        compat_info: CompatibilityInfo,
        application_shared_memory_fd: FdHandle,
    ) -> Self {
        BindApplicationArgs {
            package_name: Some(process_name.to_owned()),
            info: Some(info),
            sdk_sandbox_client_app_volume_uuid: None,
            sdk_sandbox_client_app_package: None,
            is_sdk_in_sandbox: false,
            provider_list: Some(ProviderInfoList::default()),
            test_name: None,
            profiler_info: None,
            test_arguments: None,
            test_watcher: None,
            ui_automation_connection: None,
            debug_mode: 0,
            enable_binder_tracking: false,
            track_allocation: false,
            restricted_backup_mode: false,
            persistent: false,
            config: Some(config),
            compat_info: Some(compat_info),
            services: Some(Vec::new()),
            core_settings: Some(RawBundle::core_settings_default_device()),
            build_serial: Some("unknown".to_owned()),
            autofill_options: None,
            content_capture_options: None,
            disabled_compat_changes: Some(Vec::new()),
            loggable_compat_changes: Some(Vec::new()),
            log_change_checks_to_stats_d: false,
            serialized_system_font_map: None,
            application_shared_memory_fd: Some(application_shared_memory_fd),
            start_requested_elapsed_time: 0,
            start_requested_uptime: 0,
        }
    }

    /// Writes the interface token and the arguments (the whole transaction data parcel).
    pub fn write_transaction(&self, p: &mut Parcel) -> PResult<()> {
        p.write_interface_token(APPLICATION_THREAD_DESCRIPTOR);
        self.write_args(p)
    }

    /// Writes only the arguments, in declaration order.
    pub fn write_args(&self, p: &mut Parcel) -> PResult<()> {
        p.write_string16(self.package_name.as_deref());
        write_typed_object(p, self.info.as_ref());
        p.write_string16(self.sdk_sandbox_client_app_volume_uuid.as_deref());
        p.write_string16(self.sdk_sandbox_client_app_package.as_deref());
        p.write_bool(self.is_sdk_in_sandbox);
        write_typed_object(p, self.provider_list.as_ref());
        write_typed_object(p, self.test_name.as_ref());
        match &self.profiler_info {
            None => p.write_i32(0),
            Some(pi) => {
                p.write_i32(1);
                pi.try_write(p)?;
            }
        }
        write_typed_bundle(p, self.test_arguments.as_ref());
        p.write_strong_binder(self.test_watcher.as_ref());
        p.write_strong_binder(self.ui_automation_connection.as_ref());
        p.write_i32(self.debug_mode);
        p.write_bool(self.enable_binder_tracking);
        p.write_bool(self.track_allocation);
        p.write_bool(self.restricted_backup_mode);
        p.write_bool(self.persistent);
        write_typed_object(p, self.config.as_ref());
        write_typed_object(p, self.compat_info.as_ref());
        write_services_map(p, self.services.as_deref());
        write_typed_bundle(p, self.core_settings.as_ref());
        p.write_string16(self.build_serial.as_deref());
        write_typed_object(p, self.autofill_options.as_ref());
        write_typed_object(p, self.content_capture_options.as_ref());
        p.write_i64_array(self.disabled_compat_changes.as_deref());
        p.write_i64_array(self.loggable_compat_changes.as_deref());
        p.write_bool(self.log_change_checks_to_stats_d);
        match &self.serialized_system_font_map {
            None => p.write_i32(0),
            Some(s) => {
                p.write_i32(1);
                s.0.write(p)?;
            }
        }
        match &self.application_shared_memory_fd {
            Some(fd) => fd.write(p)?,
            None => return Err(UNEXPECTED_NULL), // writeRawFileDescriptor(null) is an NPE
        }
        p.write_i64(self.start_requested_elapsed_time);
        p.write_i64(self.start_requested_uptime);
        Ok(())
    }

    /// Reads the arguments (after `enforce_interface`), as the generated Stub would.
    pub fn read_args(p: &mut Parcel) -> PResult<Self> {
        let package_name = p.read_string16()?;
        let info = read_typed_object::<ApplicationInfo>(p)?;
        let sdk_sandbox_client_app_volume_uuid = p.read_string16()?;
        let sdk_sandbox_client_app_package = p.read_string16()?;
        let is_sdk_in_sandbox = p.read_bool()?;
        let provider_list = read_typed_object::<ProviderInfoList>(p)?;
        let test_name = read_typed_object::<ComponentName>(p)?;
        let profiler_info = read_typed_object::<ProfilerInfo>(p)?;
        let test_arguments = read_typed_bundle(p)?;
        let test_watcher = p.read_strong_binder()?;
        let ui_automation_connection = p.read_strong_binder()?;
        let debug_mode = p.read_i32()?;
        let enable_binder_tracking = p.read_bool()?;
        let track_allocation = p.read_bool()?;
        let restricted_backup_mode = p.read_bool()?;
        let persistent = p.read_bool()?;
        let config = read_typed_object::<Configuration>(p)?;
        let compat_info = read_typed_object::<CompatibilityInfo>(p)?;
        let services = read_services_map(p)?;
        let core_settings = read_typed_bundle(p)?;
        let build_serial = p.read_string16()?;
        let autofill_options = read_typed_object::<AutofillOptions>(p)?;
        let content_capture_options = read_typed_object::<ContentCaptureOptions>(p)?;
        let disabled_compat_changes = p.read_i64_array()?;
        let loggable_compat_changes = p.read_i64_array()?;
        let log_change_checks_to_stats_d = p.read_bool()?;
        let serialized_system_font_map = read_typed_object::<SharedMemory>(p)?;
        let application_shared_memory_fd = Some(FdHandle::read(p)?);
        let start_requested_elapsed_time = p.read_i64()?;
        let start_requested_uptime = p.read_i64()?;
        Ok(BindApplicationArgs {
            package_name,
            info,
            sdk_sandbox_client_app_volume_uuid,
            sdk_sandbox_client_app_package,
            is_sdk_in_sandbox,
            provider_list,
            test_name,
            profiler_info,
            test_arguments,
            test_watcher,
            ui_automation_connection,
            debug_mode,
            enable_binder_tracking,
            track_allocation,
            restricted_backup_mode,
            persistent,
            config,
            compat_info,
            services,
            core_settings,
            build_serial,
            autofill_options,
            content_capture_options,
            disabled_compat_changes,
            loggable_compat_changes,
            log_change_checks_to_stats_d,
            serialized_system_font_map,
            application_shared_memory_fd,
            start_requested_elapsed_time,
            start_requested_uptime,
        })
    }
}

/// `Parcel.writeMap(Map)` of `String -> IBinder` (Parcel.java:1463): int N (-1 null) then for
/// each entry `writeValue(key)` = int `VAL_STRING`(0) + String16, `writeValue(value)` = int
/// `VAL_IBINDER`(15) + strong binder, or int `VAL_NULL`(-1) for a null value.
pub fn write_services_map(p: &mut Parcel, m: Option<&[(String, Option<SpIBinder>)]>) {
    match m {
        None => p.write_i32(-1),
        Some(m) => {
            p.write_i32(m.len() as i32);
            for (k, v) in m {
                p.write_i32(val::STRING);
                p.write_str16(k);
                match v {
                    None => p.write_i32(val::NULL),
                    Some(b) => {
                        p.write_i32(val::IBINDER);
                        p.write_strong_binder(Some(b));
                    }
                }
            }
        }
    }
}

pub fn read_services_map(p: &mut Parcel) -> PResult<Option<Vec<(String, Option<SpIBinder>)>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        if p.read_i32()? != val::STRING {
            return Err(BAD_TYPE);
        }
        let k = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        let v = match p.read_i32()? {
            val::NULL => None,
            val::IBINDER => p.read_strong_binder()?,
            _ => return Err(BAD_TYPE),
        };
        out.push((k, v));
    }
    Ok(Some(out))
}

// ---- ApplicationSharedMemory ---------------------------------------------------------------

/// `PackageManager.SDK_FEATURE_COUNT` of the Android 16 QPR2 image (google_apis_playstore x86_64):
/// 188. It is generated into `com.android.internal.pm.SystemFeaturesMetadata` at build time, so it is
/// not in the source checkout; the evidence is the app's own exception on a real bring-up
/// ("Unexpected cached SDK feature count: 300 (expected 188)", docs/BOOT.md). The features array in
/// the shared memory must have exactly this many entries.
pub const SDK_FEATURE_COUNT: usize = 188;

/// The shared memory image for a device that advertises no SDK features (every entry
/// unavailable = `i32::MIN`), with the right array length.
pub fn application_shared_memory_image_no_features() -> Vec<u8> {
    application_shared_memory_image(&vec![i32::MIN; SDK_FEATURE_COUNT]).expect("188 <= 512")
}

/// `sizeof(SharedMemory)` of `com_android_internal_os_ApplicationSharedMemory.cpp`: 8 (network
/// time) + 8 (animator scale + pad) + 2056 (system features cache) + 9240 (nonce store).
pub const APPLICATION_SHARED_MEMORY_SIZE: usize = 8 + 8 + 2056 + 9240;
/// `SystemFeaturesCache::kMaxSystemFeatures`.
pub const MAX_SYSTEM_FEATURES: usize = 512;

/// Builds the bytes of the region that `bindApplication`'s `applicationSharedMemoryFd` maps
/// (`ApplicationSharedMemory.create()` + `writeSystemFeaturesCache`), to be put in a memfd /
/// ashmem of exactly this size by the server. `feature_versions` must have exactly
/// `PackageManager.SDK_FEATURE_COUNT` entries or the app throws in `bindApplication`
/// (`SystemFeaturesCache(int[])`); `i32::MIN` marks "feature not available".
///
/// Layout (offsets from the start; all little endian):
/// * 0: `int64 latestNetworkTimeUnixEpochMillisAtZeroElapsedRealtimeMillis` = -1 (invalid)
/// * 8: `float currentAnimatorScale` = 1.0, 4 bytes padding
/// * 16: `int32 features[512]`, then `int64 featuresLength` at 2064
/// * 2072: `NonceStore` header: `int32 kMaxNonce=128`, `int32 kMaxByte=8192`,
///   `int32 mNonceOffset=24`, `int32 mByteOffset=1048`, `int32 mByteHash=0`, `int32 pad=0`;
///   then `int64 nonce[128]` (zero = unset) at 2096 and `int8 byteBlock[8192]` at 3120.
pub fn application_shared_memory_image(feature_versions: &[i32]) -> PResult<Vec<u8>> {
    if feature_versions.len() > MAX_SYSTEM_FEATURES {
        return Err(BAD_VALUE);
    }
    let mut b = vec![0u8; APPLICATION_SHARED_MEMORY_SIZE];
    b[0..8].copy_from_slice(&(-1i64).to_le_bytes());
    b[8..12].copy_from_slice(&1.0f32.to_le_bytes());
    for (i, v) in feature_versions.iter().enumerate() {
        b[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
    }
    b[2064..2072].copy_from_slice(&(feature_versions.len() as i64).to_le_bytes());
    let nonce = 2072;
    b[nonce..nonce + 4].copy_from_slice(&128i32.to_le_bytes());
    b[nonce + 4..nonce + 8].copy_from_slice(&8192i32.to_le_bytes());
    b[nonce + 8..nonce + 12].copy_from_slice(&24i32.to_le_bytes());
    b[nonce + 12..nonce + 16].copy_from_slice(&(24 + 128 * 8i32).to_le_bytes());
    Ok(b)
}

/// The services `ActivityManagerService.getCommonServicesLocked` (ActivityManagerService.java:2826)
/// puts in the `services` map for a non-isolated app, in insertion order; an entry is skipped
/// when the service is not registered with servicemanager (`addServiceToMap`). The names are
/// `Context.*_SERVICE` values (Context.java). An isolated process only gets [`ISOLATED_SERVICES`].
pub const COMMON_SERVICES: &[&str] = &[
    "package",
    "permissionmgr",
    "window",
    "alarm",
    "display",
    "network_management",
    "connectivity",
    "accessibility",
    "input_method",
    "input",
    "graphicsstats",
    "appops",
    "content",
    "jobscheduler",
    "notification",
    "vibrator",
    "account",
    "power",
    "user",
    "mount",
    "platform_compat",
    "content_capture",
];

pub const ISOLATED_SERVICES: &[&str] = &["package", "permissionmgr"];

/// Convenience: a name -> binder map in insertion order.
pub fn services_from_map(m: BTreeMap<String, SpIBinder>) -> Vec<(String, Option<SpIBinder>)> {
    m.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::{FnService, SpIBinder};
    use std::os::fd::OwnedFd;

    fn fd(path: &str) -> FdHandle {
        FdHandle::new(OwnedFd::from(std::fs::File::open(path).unwrap()))
    }

    fn local_binder() -> SpIBinder {
        SpIBinder::new_local(FnService {
            descriptor: "x.IFoo".into(),
            f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0,
        })
    }

    #[test]
    fn autofill_options_roundtrip_and_golden() {
        let o = AutofillOptions {
            logging_level: 4,
            compat_mode_enabled: true,
            augmented_autofill_enabled: false,
            whitelisted_activities_for_augmented_autofill: Some(vec![ComponentName::new("a", "b")]),
            app_disabled_expiration: 5,
            disabled_activities: Some(vec![(Some("a/b".into()), 9)]),
        };
        let mut p = Parcel::new();
        o.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(AutofillOptions::read_from_parcel(&mut p).unwrap(), o);
        assert_eq!(p.data_avail(), 0);

        // default: 4 | 0 | 0 | -1 (null set) | long 0 | 0 entries
        let mut p = Parcel::new();
        AutofillOptions::default().write_to_parcel(&mut p);
        let exp: Vec<u8> = [0i32, 0, 0, -1, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(p.data(), &exp[..]);
    }

    #[test]
    fn content_capture_options_lite_and_full() {
        let lite = ContentCaptureOptions { logging_level: 2, full: None };
        let mut p = Parcel::new();
        lite.write_to_parcel(&mut p);
        assert_eq!(p.data(), &[1, 0, 0, 0, 2, 0, 0, 0]); // lite=true, level 2
        p.rewind();
        assert_eq!(ContentCaptureOptions::read_from_parcel(&mut p).unwrap(), lite);

        let full = ContentCaptureOptions {
            logging_level: 0,
            full: Some(ContentCaptureFull {
                max_buffer_size: 500,
                idle_flushing_frequency_ms: 5000,
                text_change_flushing_frequency_ms: 1000,
                log_history_size: 10,
                disable_flush_for_view_tree_appearing: false,
                enable_receiver: true,
                content_protection_options: ContentProtectionOptions {
                    enable_receiver: false,
                    buffer_size: 150,
                    required_groups: vec![vec!["a".into(), "b".into()]],
                    optional_groups: vec![],
                    optional_groups_threshold: 0,
                },
                whitelisted_components: None,
            }),
        };
        let mut p = Parcel::new();
        full.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(ContentCaptureOptions::read_from_parcel(&mut p).unwrap(), full);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn services_map_wire() {
        let b = local_binder();
        let mut p = Parcel::new();
        write_services_map(&mut p, Some(&[("package".into(), Some(b.clone())), ("x".into(), None)]));
        // N=2 | VAL_STRING 0 | String16 "package" (7 chars: 4 + 16) | VAL_IBINDER 15 | binder obj
        assert_eq!(&p.data()[..4], &2i32.to_le_bytes());
        assert_eq!(&p.data()[4..8], &0i32.to_le_bytes());
        assert_eq!(&p.data()[8..12], &7i32.to_le_bytes());
        assert_eq!(&p.data()[28..32], &15i32.to_le_bytes());
        p.rewind();
        let m = read_services_map(&mut p).unwrap().unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].0, "package");
        assert!(m[0].1.as_ref().unwrap().ptr_eq(&b));
        assert_eq!(m[1].0, "x");
        assert!(m[1].1.is_none());
    }

    #[test]
    fn typed_bundle_uses_zero_for_null() {
        let mut p = Parcel::new();
        write_typed_bundle(&mut p, None);
        write_typed_bundle(&mut p, Some(&RawBundle::empty()));
        assert_eq!(p.data(), &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        p.rewind();
        assert_eq!(read_typed_bundle(&mut p).unwrap(), None);
        assert_eq!(read_typed_bundle(&mut p).unwrap(), Some(RawBundle::empty()));
    }

    #[test]
    fn bind_application_roundtrip() {
        let app = ApplicationInfo::minimal("org.test", "/data/app/t/base.apk", "/data/user/0/org.test", 10042, 35);
        let mut args = BindApplicationArgs::for_app(
            "org.test",
            app.clone(),
            Configuration::phone(),
            CompatibilityInfo::default_info(400, 400),
            fd("/dev/null"),
        );
        let watcher = local_binder();
        args.test_watcher = Some(watcher.clone());
        args.test_name = Some(ComponentName::new("org.test", "org.test.Instr"));
        args.test_arguments = Some(RawBundle::empty());
        args.services = Some(vec![("package".into(), Some(local_binder()))]);
        args.disabled_compat_changes = Some(vec![1, 2, 3]);
        args.loggable_compat_changes = None;
        args.build_serial = Some("unknown".into());
        args.autofill_options = Some(AutofillOptions { logging_level: 1, ..Default::default() });
        args.content_capture_options = Some(ContentCaptureOptions { logging_level: 0, full: None });
        args.serialized_system_font_map = Some(SharedMemory(fd("/proc/self/exe")));
        args.profiler_info = Some(ProfilerInfo { agent: Some("agent.so".into()), ..Default::default() });
        args.provider_list = Some(ProviderInfoList(vec![ProviderInfo::new(
            ComponentInfo::new(app.clone(), "org.test.P"),
            "org.test.auth",
        )]));
        args.start_requested_elapsed_time = 1234;
        args.start_requested_uptime = 5678;

        let mut p = Parcel::new();
        args.write_transaction(&mut p).unwrap();
        // header: policy, work source, 'SYST', descriptor
        assert_eq!(&p.data()[8..12], b"TSYS");
        p.rewind();
        assert!(p.enforce_interface(APPLICATION_THREAD_DESCRIPTOR));
        let r = BindApplicationArgs::read_args(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0, "all arguments consumed");
        assert_eq!(r.package_name.as_deref(), Some("org.test"));
        assert_eq!(r.info.as_ref(), Some(&app));
        assert_eq!(r.config, args.config);
        assert_eq!(r.compat_info, args.compat_info);
        assert_eq!(r.test_name, args.test_name);
        assert_eq!(r.test_arguments, args.test_arguments);
        assert!(r.test_watcher.as_ref().unwrap().ptr_eq(&watcher));
        assert!(r.ui_automation_connection.is_none());
        assert_eq!(r.disabled_compat_changes, Some(vec![1, 2, 3]));
        assert_eq!(r.loggable_compat_changes, None);
        assert_eq!(r.autofill_options, args.autofill_options);
        assert_eq!(r.content_capture_options, args.content_capture_options);
        assert_eq!(r.serialized_system_font_map, args.serialized_system_font_map);
        assert_eq!(r.application_shared_memory_fd, args.application_shared_memory_fd);
        assert_eq!(r.profiler_info, args.profiler_info);
        assert_eq!(r.provider_list, args.provider_list);
        assert_eq!(r.start_requested_elapsed_time, 1234);
        assert_eq!(r.start_requested_uptime, 5678);
        assert_eq!(r.services.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn missing_application_shared_memory_fd_is_an_error() {
        let mut args = BindApplicationArgs::for_app(
            "x",
            ApplicationInfo::default(),
            Configuration::default(),
            CompatibilityInfo::default_info(160, 160),
            fd("/dev/null"),
        );
        args.application_shared_memory_fd = None;
        assert_eq!(args.write_args(&mut Parcel::new()), Err(UNEXPECTED_NULL));
    }

    #[test]
    fn default_args_are_what_a_real_app_accepts() {
        let a = BindApplicationArgs::for_app(
            "x",
            ApplicationInfo::default(),
            Configuration::phone(),
            CompatibilityInfo::default_info(400, 400),
            fd("/dev/null"),
        );
        // core settings = {"0": {}}, cross-checked against rbabi-intent's encoder
        let mut b = rbabi_intent::Bundle::new();
        b.put("0", rbabi_intent::Value::Bundle(Box::new(rbabi_intent::Bundle::new())));
        assert_eq!(a.core_settings.unwrap().0, b.to_wire().unwrap());
        assert!(a.compat_info.unwrap().camera_compatibility_info.is_some());
        let img = application_shared_memory_image_no_features();
        assert_eq!(img.len(), APPLICATION_SHARED_MEMORY_SIZE);
        assert_eq!(&img[2064..2072], &188i64.to_le_bytes());
        assert_eq!(&img[16 + 187 * 4..16 + 188 * 4], &i32::MIN.to_le_bytes());
        assert_eq!(&img[16 + 188 * 4..16 + 189 * 4], &[0; 4]);
    }

    #[test]
    fn application_shared_memory_layout() {
        assert_eq!(APPLICATION_SHARED_MEMORY_SIZE, 11312);
        let img = application_shared_memory_image(&[i32::MIN, 3, 1]).unwrap();
        assert_eq!(img.len(), 11312);
        assert_eq!(&img[0..8], &(-1i64).to_le_bytes());
        assert_eq!(&img[8..12], &1.0f32.to_le_bytes());
        assert_eq!(&img[16..20], &i32::MIN.to_le_bytes());
        assert_eq!(&img[24..28], &1i32.to_le_bytes());
        assert_eq!(&img[2064..2072], &3i64.to_le_bytes());
        assert_eq!(&img[2072..2076], &128i32.to_le_bytes());
        assert_eq!(&img[2076..2080], &8192i32.to_le_bytes());
        assert_eq!(&img[2080..2084], &24i32.to_le_bytes());
        assert_eq!(&img[2084..2088], &1048i32.to_le_bytes());
        assert!(application_shared_memory_image(&vec![0; 513]).is_err());
    }
}
