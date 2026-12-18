//! Plain data types shared by the whole crate (ids, handles, package-side descriptions).
//!
//! The binder adapter converts between these and the wire parcelables (`rbabi-*`). Every struct
//! that stands for a Java parcelable carries a `handle: u64` that the adapter uses to find the
//! full parcelable again (the core never needs the bytes).

use crate::consts::*;

pub type Pid = i32;
pub type Uid = i32;
pub type UserId = i32;
/// Milliseconds on the monotonic clock (`SystemClock.uptimeMillis`).
pub type Millis = u64;

macro_rules! id_type {
    ($(#[$m:meta])* $name:ident($inner:ty)) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub $inner);
    };
}

id_type!(/// Stable handle of a `ProcessRecord` (valid before a pid exists).
    ProcId(u32));
id_type!(/// `ServiceRecord`; also the service *token* binder the app side sees.
    ServiceId(u32));
id_type!(/// `IntentBindRecord`; the `bindToken` of `scheduleBindService`.
    BindingId(u32));
id_type!(/// `ConnectionRecord`.
    ConnId(u32));
id_type!(/// `ContentProviderRecord`.
    ProviderId(u32));
id_type!(/// `ContentProviderConnection`; the binder the client gets back in `ContentProviderHolder.connection`.
    ProviderConnId(u32));
id_type!(/// The app's `IApplicationThread` binder (adapter-defined identity).
    ThreadHandle(u64));
id_type!(/// A client's `IServiceConnection` binder (adapter-defined identity).
    ConnHandle(u64));
id_type!(/// Any other `IBinder` (published service binder, `IContentProvider`).
    BinderHandle(u64));
id_type!(/// Token of an external provider client (`getContentProviderExternal`).
    ExternalToken(u64));
id_type!(/// Opaque handle to a `Notification` parcelable kept by the adapter.
    NotificationRef(u64));

/// `android.content.ComponentName`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentName {
    pub package: String,
    pub class: String,
}

impl ComponentName {
    pub fn new(package: &str, class: &str) -> Self {
        Self { package: package.to_string(), class: class.to_string() }
    }
    /// `flattenToShortString`.
    pub fn flatten_short(&self) -> String {
        match self.class.strip_prefix(&self.package) {
            Some(rest) if rest.starts_with('.') => format!("{}/{}", self.package, rest),
            _ => format!("{}/{}", self.package, self.class),
        }
    }
}

/// An `Intent`, reduced to what AMS needs: the `Intent.FilterComparison` identity (action, data,
/// type, categories, component, ...: everything except extras) as a string the adapter computes,
/// and an opaque handle for the real parcel.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IntentRef {
    pub key: String,
    pub handle: u64,
}

impl IntentRef {
    pub fn new(key: &str, handle: u64) -> Self {
        Self { key: key.to_string(), handle }
    }
}

/// Subset of `ApplicationInfo` AMS reads while managing processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub package_name: String,
    /// `ApplicationInfo.uid` (user-qualified: `user * 100000 + appId`).
    pub uid: Uid,
    pub process_name: String,
    pub target_sdk_version: i32,
    /// `ApplicationInfo.flags` (`APP_FLAG_*`).
    pub flags: i32,
    pub data_dir: String,
    pub se_info: String,
    pub primary_cpu_abi: Option<String>,
    pub native_library_dir: String,
    pub long_version_code: i64,
    pub is_instant_app: bool,
    /// `ApplicationInfo.isProfileableByShell()`.
    pub profileable_by_shell: bool,
    pub profileable: bool,
    /// Hidden-API enforcement policy (`ApplicationInfo.getHiddenApiEnforcementPolicy`), 0..=3.
    pub hidden_api_policy: i32,
    /// `Zygote.DISABLE_TEST_API_ENFORCEMENT_POLICY`: an instrumentation started without `--no-test-api-access` may call @TestApi / @SystemApi methods.
    pub disable_test_api_checks: bool,
    /// Packages sharing this uid (sharedUserId); empty if none.
    pub shared_user_packages: Vec<String>,
    /// Adapter key for the full `ApplicationInfo` parcelable.
    pub handle: u64,
}

impl AppInfo {
    pub fn new(package: &str, uid: Uid) -> Self {
        Self {
            package_name: package.to_string(),
            uid,
            process_name: package.to_string(),
            target_sdk_version: 36,
            flags: 0,
            data_dir: format!("/data/user/{}/{}", user_id_of(uid), package),
            se_info: "default:targetSdkVersion=36:complete".to_string(),
            primary_cpu_abi: Some("arm64-v8a".to_string()),
            native_library_dir: String::new(),
            long_version_code: 1,
            is_instant_app: false,
            profileable_by_shell: false,
            profileable: false,
            hidden_api_policy: 2,
            disable_test_api_checks: false,
            shared_user_packages: Vec::new(),
            handle: 0,
        }
    }
    pub fn is_persistent(&self) -> bool {
        self.flags & APP_FLAG_PERSISTENT != 0
    }
    pub fn is_system(&self) -> bool {
        self.flags & APP_FLAG_SYSTEM != 0
    }
    pub fn is_debuggable(&self) -> bool {
        self.flags & APP_FLAG_DEBUGGABLE != 0
    }
    pub fn user_id(&self) -> UserId {
        user_id_of(self.uid)
    }
}

/// Subset of `ServiceInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    pub name: ComponentName,
    pub app: AppInfo,
    pub process_name: String,
    /// `ServiceInfo.flags` (`SERVICE_FLAG_*`).
    pub flags: i32,
    pub exported: bool,
    pub permission: Option<String>,
    /// Manifest `android:foregroundServiceType` (bitmask).
    pub foreground_service_type: i32,
    pub handle: u64,
}

impl ServiceInfo {
    pub fn new(app: &AppInfo, class: &str) -> Self {
        Self {
            name: ComponentName::new(&app.package_name, class),
            app: app.clone(),
            process_name: app.process_name.clone(),
            flags: 0,
            exported: true,
            permission: None,
            foreground_service_type: 0,
            handle: 0,
        }
    }
    pub fn is_isolated(&self) -> bool {
        self.flags & SERVICE_FLAG_ISOLATED_PROCESS != 0
    }
}

/// Subset of `ProviderInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub name: ComponentName,
    pub app: AppInfo,
    pub process_name: String,
    /// `;`-separated authorities.
    pub authority: String,
    pub multiprocess: bool,
    pub exported: bool,
    pub init_order: i32,
    pub flags: i32,
    pub handle: u64,
}

impl ProviderInfo {
    pub fn new(app: &AppInfo, class: &str, authority: &str) -> Self {
        Self {
            name: ComponentName::new(&app.package_name, class),
            app: app.clone(),
            process_name: app.process_name.clone(),
            authority: authority.to_string(),
            multiprocess: false,
            exported: true,
            init_order: 0,
            flags: 0,
            handle: 0,
        }
    }
    pub fn authorities(&self) -> Vec<String> {
        self.authority.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect()
    }
}

/// Why a foreground-service start from the background is (not) allowed
/// (`PowerExemptionManager.REASON_*`, reduced to the cases the core can decide).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FgsAllowReason {
    /// `REASON_DENIED`.
    Denied,
    /// Caller (or the bound-by client) is at `PROCESS_STATE_BOUND_TOP` or better / has BFSL.
    ProcStateTopOrBfsl,
    /// `REASON_SYSTEM_UID`.
    SystemUid,
    /// Holds `START_FOREGROUND_SERVICES_FROM_BACKGROUND`.
    Permission,
    /// On a power-exemption allowlist (`PermissionSource::fgs_start_allowlisted`).
    Allowlisted,
    /// The service is bound by a client that is allowed (`BIND_ALLOW_FOREGROUND_SERVICE_STARTS_FROM_BACKGROUND`).
    BoundByAllowedClient,
    /// Started while the target app was already allowed (e.g. app itself in an allowed state).
    SelfAllowed,
}

/// Exceptions `ActiveServices` throws at the binder boundary. The adapter maps each to the
/// `Status` exception code of the same name (`SecurityException` -> EX_SECURITY, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcError {
    /// `SecurityException`.
    Security(String),
    /// `IllegalArgumentException`.
    IllegalArgument(String),
    /// `IllegalStateException`.
    IllegalState(String),
    /// `NullPointerException`.
    NullPointer(String),
    /// `ForegroundServiceStartNotAllowedException` (android.app, Parcelable exception).
    ForegroundServiceStartNotAllowed(String),
    /// `MissingForegroundServiceTypeException`.
    MissingForegroundServiceType(String),
    /// `InvalidForegroundServiceTypeException`.
    InvalidForegroundServiceType(String),
    /// `StartForegroundCalledOnStoppedServiceException`.
    StartForegroundCalledOnStoppedService(String),
}

impl ProcError {
    pub fn message(&self) -> &str {
        match self {
            ProcError::Security(m)
            | ProcError::IllegalArgument(m)
            | ProcError::IllegalState(m)
            | ProcError::NullPointer(m)
            | ProcError::ForegroundServiceStartNotAllowed(m)
            | ProcError::MissingForegroundServiceType(m)
            | ProcError::InvalidForegroundServiceType(m)
            | ProcError::StartForegroundCalledOnStoppedService(m) => m,
        }
    }
}

impl std::fmt::Display for ProcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", std::mem::discriminant(self), self.message())
    }
}
impl std::error::Error for ProcError {}

pub type ProcResult<T> = Result<T, ProcError>;
