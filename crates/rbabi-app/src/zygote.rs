//! The zygote spawn protocol: what `ActivityManagerService`/`ProcessList` send to
//! `/dev/socket/zygote` to start an app process, in pure Rust, plus a fake server for tests.
//!
//! Sources (Android 16 QPR2):
//! * client: `frameworks/base/core/java/android/os/ZygoteProcess.java` (`startViaZygote` :632,
//!   `zygoteSendArgsAndGetResult` :421, `attemptZygoteSendArgsAndGetResult` :464,
//!   `attemptUsapSendArgsAndGetResult` :493, `ZygoteState.connect` :185, `getAbiList` :386);
//! * server: `core/java/com/android/internal/os/{ZygoteArguments,ZygoteConnection,Zygote}.java`
//!   and `core/jni/com_android_internal_os_ZygoteCommandBuffer.cpp` (framing);
//! * caller: `services/core/java/com/android/server/am/ProcessList.java` (`startProcessLocked`
//!   :1869-2120, `startProcess` :2453, `computeGidsForProcess` :1809).
//!
//! Wire format of one command (text, UTF-8, `\n` terminated lines): the argument count `N` as
//! decimal, then `N` argument lines. Reply: big-endian (`DataOutputStream`) `int32 pid`
//! (negative = failure) then one byte `boolean usingWrapper`. The control commands
//! (`--query-abi-list`, ...) have their own replies, see [`ZygoteRequest`].

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

// ---- constants -------------------------------------------------------------------------------

pub const PRIMARY_SOCKET: &str = "/dev/socket/zygote";
pub const SECONDARY_SOCKET: &str = "/dev/socket/zygote_secondary";
pub const USAP_POOL_PRIMARY_SOCKET: &str = "/dev/socket/usap_pool_primary";
pub const USAP_POOL_SECONDARY_SOCKET: &str = "/dev/socket/usap_pool_secondary";

/// The class every app process runs `main` of (ProcessList.java:2119).
pub const APP_ENTRY_POINT: &str = "android.app.ActivityThread";
/// `ActivityThread.PROC_START_SEQ_IDENT` (ActivityThread.java:383): `seq=<startSeq>`.
pub const PROC_START_SEQ_IDENT: &str = "seq=";

pub const SYSTEM_UID: u32 = 1000;
pub const FIRST_APPLICATION_UID: i32 = 10000;
pub const LAST_APPLICATION_UID: i32 = 19999;
pub const FIRST_APP_ZYGOTE_ISOLATED_UID: i32 = 90000;
pub const FIRST_ISOLATED_UID: i32 = 99000;
pub const LAST_ISOLATED_UID: i32 = 99999;
pub const WEBVIEW_ZYGOTE_UID: i32 = 1053;
pub const PER_USER_RANGE: i32 = 100000;

/// `Zygote.java:67-130` runtime flag bits (`--runtime-flags=`).
pub mod runtime_flags {
    pub const DEBUG_ENABLE_JDWP: i32 = 1;
    pub const DEBUG_ENABLE_CHECKJNI: i32 = 1 << 1;
    pub const DEBUG_ENABLE_ASSERT: i32 = 1 << 2;
    pub const DEBUG_ENABLE_SAFEMODE: i32 = 1 << 3;
    pub const DEBUG_ENABLE_JNI_LOGGING: i32 = 1 << 4;
    pub const DEBUG_GENERATE_DEBUG_INFO: i32 = 1 << 5;
    pub const DEBUG_ALWAYS_JIT: i32 = 1 << 6;
    pub const DEBUG_NATIVE_DEBUGGABLE: i32 = 1 << 7;
    pub const DEBUG_JAVA_DEBUGGABLE: i32 = 1 << 8;
    pub const DISABLE_VERIFIER: i32 = 1 << 9;
    pub const ONLY_USE_SYSTEM_OAT_FILES: i32 = 1 << 10;
    pub const DEBUG_GENERATE_MINI_DEBUG_INFO: i32 = 1 << 11;
    /// `(1 << 12) | (1 << 13)`: hidden API enforcement policy (`policy << 12`).
    pub const API_ENFORCEMENT_POLICY_MASK: i32 = (1 << 12) | (1 << 13);
    pub const API_ENFORCEMENT_POLICY_SHIFT: i32 = 12;
    pub const PROFILE_SYSTEM_SERVER: i32 = 1 << 14;
    pub const PROFILE_FROM_SHELL: i32 = 1 << 15;
    pub const USE_APP_IMAGE_STARTUP_CACHE: i32 = 1 << 16;
    pub const DEBUG_IGNORE_APP_SIGNAL_HANDLER: i32 = 1 << 17;
    pub const DISABLE_TEST_API_ENFORCEMENT_POLICY: i32 = 1 << 18;
    pub const MEMORY_TAG_LEVEL_MASK: i32 = (1 << 19) | (1 << 20);
    pub const MEMORY_TAG_LEVEL_TBI: i32 = 1 << 19;
    pub const MEMORY_TAG_LEVEL_ASYNC: i32 = 2 << 19;
    pub const MEMORY_TAG_LEVEL_SYNC: i32 = 3 << 19;
    pub const GWP_ASAN_LEVEL_MASK: i32 = (1 << 21) | (1 << 22);
    pub const GWP_ASAN_LEVEL_NEVER: i32 = 0 << 21;
    pub const GWP_ASAN_LEVEL_LOTTERY: i32 = 1 << 21;
    pub const GWP_ASAN_LEVEL_ALWAYS: i32 = 2 << 21;
    pub const GWP_ASAN_LEVEL_DEFAULT: i32 = 3 << 21;
    pub const NATIVE_HEAP_ZERO_INIT_ENABLED: i32 = 1 << 23;
    pub const PROFILEABLE: i32 = 1 << 24;
    pub const DEBUG_ENABLE_PTRACE: i32 = 1 << 25;
    pub const ENABLE_PAGE_SIZE_APP_COMPAT: i32 = 1 << 26;
}

/// `Process.ZYGOTE_POLICY_FLAG_*` (Process.java:647-679): only used to decide on USAP.
pub mod policy {
    pub const EMPTY: i32 = 0;
    pub const LATENCY_SENSITIVE: i32 = 1 << 0;
    pub const BATCH_LAUNCH: i32 = 1 << 1;
    pub const SYSTEM_PROCESS: i32 = 1 << 2;
    pub const NATIVE_PROCESS: i32 = 1 << 3;
}

/// `--mount-external-*` flags (`Zygote.MOUNT_EXTERNAL_*`). The numeric `IVold.REMOUNT_MODE_*`
/// values are not in the source checkout (UNVERIFIED: 0, 1, 2, 4, 5 in AOSP's IVold.aidl); only
/// the flag text goes on the wire, and `None` produces no flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MountExternal {
    #[default]
    None,
    Default,
    Installer,
    PassThrough,
    AndroidWritable,
}

impl MountExternal {
    pub fn flag(self) -> Option<&'static str> {
        match self {
            MountExternal::None => None,
            MountExternal::Default => Some("--mount-external-default"),
            MountExternal::Installer => Some("--mount-external-installer"),
            MountExternal::PassThrough => Some("--mount-external-pass-through"),
            MountExternal::AndroidWritable => Some("--mount-external-android-writable"),
        }
    }
}

// ---- errors ----------------------------------------------------------------------------------

#[derive(Debug)]
pub enum ZygoteError {
    Io(io::Error),
    /// `ZygoteStartFailedEx`: the request itself is unacceptable, or the zygote answered -1.
    StartFailed(String),
    /// The peer sent something the protocol does not allow.
    Protocol(String),
}

impl std::fmt::Display for ZygoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZygoteError::Io(e) => write!(f, "zygote i/o error: {e}"),
            ZygoteError::StartFailed(m) => write!(f, "zygote start failed: {m}"),
            ZygoteError::Protocol(m) => write!(f, "zygote protocol error: {m}"),
        }
    }
}
impl std::error::Error for ZygoteError {}
impl From<io::Error> for ZygoteError {
    fn from(e: io::Error) -> Self {
        ZygoteError::Io(e)
    }
}

pub type ZResult<T> = Result<T, ZygoteError>;

// ---- building the argument list (client) ---------------------------------------------------

/// `(package, volume uuid, inode)` entries of `--pkg-data-info-map` /
/// `--allowlisted-data-info-map`. The uuid is the string `Pair.first` (`"null"` for internal
/// storage, as `String.valueOf(null)`-style output of the Java concatenation).
pub type DataInfo = (String, Option<String>, i64);

/// Everything `ZygoteProcess.startViaZygote` takes. [`AppSpawn::to_args`] is a literal port of
/// its argument assembly (ZygoteProcess.java:632-800).
#[derive(Debug, Clone, PartialEq)]
pub struct AppSpawn {
    /// `processClass`: the class whose `main` runs. [`APP_ENTRY_POINT`] for an app.
    pub process_class: String,
    pub nice_name: Option<String>,
    pub uid: i32,
    pub gid: i32,
    pub gids: Vec<i32>,
    pub runtime_flags: i32,
    pub mount_external: MountExternal,
    pub target_sdk_version: i32,
    pub se_info: Option<String>,
    /// The ABI selects *which zygote socket* to use; it is not sent.
    pub abi: String,
    pub instruction_set: Option<String>,
    pub app_data_dir: Option<String>,
    pub invoke_with: Option<String>,
    pub start_child_zygote: bool,
    pub package_name: Option<String>,
    pub is_top_app: bool,
    pub disabled_compat_changes: Vec<i64>,
    pub pkg_data_info_map: Vec<DataInfo>,
    pub allowlisted_data_info_list: Vec<DataInfo>,
    pub bind_mount_app_data_dirs: bool,
    pub bind_mount_app_storage_dirs: bool,
    pub bind_mount_override_sysprops: bool,
    /// `zygoteArgs`: appended after the class name. For an app: `["seq=<startSeq>"]`.
    pub extra_args: Vec<String>,
}

impl AppSpawn {
    /// A regular (non-isolated, non-debuggable) app process as `ProcessList.startProcess` asks
    /// for it: `uid == gid`, entry point `android.app.ActivityThread`, extra arg `seq=<start_seq>`,
    /// `--setgroups`, `--nice-name=<process>`, `--seinfo`, `--instruction-set`,
    /// `--app-data-dir`, `--package-name`.
    #[allow(clippy::too_many_arguments)]
    pub fn app(
        process_name: &str,
        package_name: &str,
        uid: i32,
        gids: Vec<i32>,
        runtime_flags: i32,
        mount_external: MountExternal,
        target_sdk_version: i32,
        se_info: &str,
        abi: &str,
        instruction_set: &str,
        data_dir: &str,
        start_seq: i64,
    ) -> Self {
        AppSpawn {
            process_class: APP_ENTRY_POINT.to_owned(),
            nice_name: Some(process_name.to_owned()),
            uid,
            gid: uid,
            gids,
            runtime_flags,
            mount_external,
            target_sdk_version,
            se_info: Some(se_info.to_owned()),
            abi: abi.to_owned(),
            instruction_set: Some(instruction_set.to_owned()),
            app_data_dir: Some(data_dir.to_owned()),
            invoke_with: None,
            start_child_zygote: false,
            package_name: Some(package_name.to_owned()),
            is_top_app: false,
            disabled_compat_changes: Vec::new(),
            pkg_data_info_map: Vec::new(),
            allowlisted_data_info_list: Vec::new(),
            bind_mount_app_data_dirs: false,
            bind_mount_app_storage_dirs: false,
            bind_mount_override_sysprops: false,
            extra_args: vec![format!("{PROC_START_SEQ_IDENT}{start_seq}")],
        }
    }

    /// `ZygoteProcess.startChildZygote` (ZygoteProcess.java:1305-1340): a WebView/app zygote.
    /// `socket_name` is the abstract socket the child will listen on
    /// (`processClass + "/" + UUID`).
    #[allow(clippy::too_many_arguments)]
    pub fn child_zygote(
        process_class: &str,
        nice_name: &str,
        uid: i32,
        gid: i32,
        gids: Vec<i32>,
        runtime_flags: i32,
        se_info: &str,
        abi: &str,
        accepted_abi_list: &str,
        instruction_set: Option<&str>,
        uid_range_start: i32,
        uid_range_end: i32,
        socket_name: &str,
    ) -> Self {
        AppSpawn {
            process_class: process_class.to_owned(),
            nice_name: Some(nice_name.to_owned()),
            uid,
            gid,
            gids,
            runtime_flags,
            mount_external: MountExternal::None,
            target_sdk_version: 0,
            se_info: Some(se_info.to_owned()),
            abi: abi.to_owned(),
            instruction_set: instruction_set.map(str::to_owned),
            app_data_dir: None,
            invoke_with: None,
            start_child_zygote: true,
            package_name: None,
            is_top_app: false,
            disabled_compat_changes: Vec::new(),
            pkg_data_info_map: Vec::new(),
            allowlisted_data_info_list: Vec::new(),
            bind_mount_app_data_dirs: true,
            bind_mount_app_storage_dirs: false,
            bind_mount_override_sysprops: false,
            extra_args: vec![
                format!("--zygote-socket={socket_name}"),
                format!("--abi-list={accepted_abi_list}"),
                format!("--uid-range-start={uid_range_start}"),
                format!("--uid-range-end={uid_range_end}"),
            ],
        }
    }

    /// The argument list exactly as `startViaZygote` builds it (order matters: `--runtime-args`,
    /// `--setuid=`, `--setgid=`, `--runtime-flags=` must come first).
    pub fn to_args(&self) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        a.push("--runtime-args".into());
        a.push(format!("--setuid={}", self.uid));
        a.push(format!("--setgid={}", self.gid));
        a.push(format!("--runtime-flags={}", self.runtime_flags));
        if let Some(f) = self.mount_external.flag() {
            a.push(f.into());
        }
        a.push(format!("--target-sdk-version={}", self.target_sdk_version));
        if !self.gids.is_empty() {
            let g: Vec<String> = self.gids.iter().map(|g| g.to_string()).collect();
            a.push(format!("--setgroups={}", g.join(",")));
        }
        if let Some(n) = &self.nice_name {
            a.push(format!("--nice-name={n}"));
        }
        if let Some(s) = &self.se_info {
            a.push(format!("--seinfo={s}"));
        }
        if let Some(s) = &self.instruction_set {
            a.push(format!("--instruction-set={s}"));
        }
        if let Some(s) = &self.app_data_dir {
            a.push(format!("--app-data-dir={s}"));
        }
        if let Some(w) = &self.invoke_with {
            a.push("--invoke-with".into());
            a.push(w.clone());
        }
        if self.start_child_zygote {
            a.push("--start-child-zygote".into());
        }
        if let Some(p) = &self.package_name {
            a.push(format!("--package-name={p}"));
        }
        if self.is_top_app {
            a.push("--is-top-app".into());
        }
        if !self.pkg_data_info_map.is_empty() {
            a.push(format!("--pkg-data-info-map={}", join_data_info(&self.pkg_data_info_map)));
        }
        if !self.allowlisted_data_info_list.is_empty() {
            a.push(format!(
                "--allowlisted-data-info-map={}",
                join_data_info(&self.allowlisted_data_info_list)
            ));
        }
        if self.bind_mount_app_storage_dirs {
            a.push("--bind-mount-storage-dirs".into());
        }
        if self.bind_mount_app_data_dirs {
            a.push("--bind-mount-data-dirs".into());
        }
        if self.bind_mount_override_sysprops {
            a.push("--bind-mount-sysprop-overrides".into());
        }
        if !self.disabled_compat_changes.is_empty() {
            let c: Vec<String> = self.disabled_compat_changes.iter().map(|c| c.to_string()).collect();
            a.push(format!("--disabled-compat-changes={}", c.join(",")));
        }
        a.push(self.process_class.clone());
        a.extend(self.extra_args.iter().cloned());
        a
    }

    /// The bytes to put on the socket for this spawn.
    pub fn to_command(&self) -> ZResult<Vec<u8>> {
        encode_command(&self.to_args())
    }
}

fn join_data_info(v: &[DataInfo]) -> String {
    let mut s = String::new();
    for (i, (pkg, uuid, inode)) in v.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(pkg);
        s.push(',');
        s.push_str(uuid.as_deref().unwrap_or("null"));
        s.push(',');
        s.push_str(&inode.to_string());
    }
    s
}

/// `ProcessList.computeGidsForProcess` (ProcessList.java:1809). `perm_gids` are the gids granted
/// by the app's permissions (`IPackageManager.getPackageGids`).
pub fn compute_gids_for_process(
    mount_external: MountExternal,
    uid: i32,
    perm_gids: &[i32],
    external_storage_access: bool,
) -> Vec<i32> {
    const SDCARD_RW_GID: i32 = 1015;
    const MEDIA_RW_GID: i32 = 1023;
    const EXTERNAL_STORAGE_GID: i32 = 1077;
    const EXT_DATA_RW_GID: i32 = 1078;
    const EXT_OBB_RW_GID: i32 = 1079;
    const SHARED_USER_GID: i32 = 9997;
    const FIRST_SHARED_APPLICATION_GID: i32 = 50000;
    const FIRST_APPLICATION_CACHE_GID: i32 = 20000;

    let user_id = uid / PER_USER_RANGE;
    let app_id = uid % PER_USER_RANGE;
    let get_uid = |user: i32, app: i32| user * PER_USER_RANGE + (app % PER_USER_RANGE);
    // UserHandle.getSharedAppGid / getCacheAppGid / getUserGid
    let shared = if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
        (app_id - FIRST_APPLICATION_UID) + FIRST_SHARED_APPLICATION_GID
    } else if (0..=FIRST_APPLICATION_UID).contains(&app_id) {
        app_id
    } else {
        -1
    };
    let cache = if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
        get_uid(user_id, (app_id - FIRST_APPLICATION_UID) + FIRST_APPLICATION_CACHE_GID)
    } else {
        -1
    };
    let user_gid = get_uid(user_id, SHARED_USER_GID);

    let mut g: Vec<i32> = perm_gids.to_vec();
    if shared != -1 {
        g.push(shared);
    }
    if cache != -1 {
        g.push(cache);
    }
    if user_gid != -1 {
        g.push(user_gid);
    }
    if matches!(mount_external, MountExternal::AndroidWritable | MountExternal::PassThrough) {
        g.push(get_uid(user_id, SDCARD_RW_GID));
        g.push(EXT_DATA_RW_GID);
        g.push(EXT_OBB_RW_GID);
    }
    if mount_external == MountExternal::Installer {
        g.push(EXT_OBB_RW_GID);
    }
    if mount_external == MountExternal::PassThrough {
        g.push(MEDIA_RW_GID);
    }
    if external_storage_access {
        g.push(EXTERNAL_STORAGE_GID);
    }
    g
}

// ---- framing ---------------------------------------------------------------------------------

/// `ZygoteCommandBuffer`'s `MAX_COMMAND_BYTES` (com_android_internal_os_ZygoteCommandBuffer.cpp:52).
pub const MAX_COMMAND_BYTES: usize = 32768;

/// `zygoteSendArgsAndGetResult`'s framing (ZygoteProcess.java:421-461): rejects `\n`, `\r`, NUL
/// inside an argument, then `"<N>\n" + args joined by "\n" + "\n"`.
pub fn encode_command(args: &[String]) -> ZResult<Vec<u8>> {
    for a in args {
        if a.contains('\n') {
            return Err(ZygoteError::StartFailed("Embedded newlines not allowed".into()));
        } else if a.contains('\r') {
            return Err(ZygoteError::StartFailed("Embedded carriage returns not allowed".into()));
        } else if a.contains('\0') {
            return Err(ZygoteError::StartFailed("Embedded nulls not allowed".into()));
        }
    }
    let mut s = format!("{}\n", args.len());
    s.push_str(&args.join("\n"));
    s.push('\n');
    if s.len() >= MAX_COMMAND_BYTES {
        // the zygote's buffer is MAX_COMMAND_BYTES and "overflowed: command too long" kills it
        return Err(ZygoteError::StartFailed("command too long".into()));
    }
    Ok(s.into_bytes())
}

/// Reads one command (count line + arguments) the way `ZygoteCommandBuffer` does. `Ok(None)` at
/// a clean end of stream (the peer closed between commands).
pub fn read_command<R: BufRead>(r: &mut R) -> ZResult<Option<Vec<String>>> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    // `atol` semantics: leading digits; "Unreasonable argument count" outside (0, 16384).
    let digits: String = line.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: i64 = digits.parse().unwrap_or(0);
    if n <= 0 || n >= (MAX_COMMAND_BYTES / 2) as i64 {
        return Err(ZygoteError::Protocol(format!("Unreasonable argument count {n}")));
    }
    let mut args = Vec::with_capacity(n as usize);
    let mut total = line.len();
    for _ in 0..n {
        let mut a = String::new();
        if r.read_line(&mut a)? == 0 {
            return Err(ZygoteError::Protocol("EOF inside a command".into()));
        }
        total += a.len();
        if total >= MAX_COMMAND_BYTES {
            return Err(ZygoteError::Protocol("ZygoteCommandBuffer overflowed: command too long".into()));
        }
        if a.ends_with('\n') {
            a.pop();
        } else {
            return Err(ZygoteError::Protocol("EOF inside a command".into()));
        }
        args.push(a);
    }
    Ok(Some(args))
}

// ---- parsing a request (server) ------------------------------------------------------------

/// A parsed spawn command: `ZygoteArguments` (ZygoteArguments.java:30-110).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpawnRequest {
    pub uid: Option<i32>,
    pub gid: Option<i32>,
    pub gids: Option<Vec<i32>>,
    pub runtime_flags: i32,
    pub mount_external: MountExternal,
    pub target_sdk_version: Option<i32>,
    pub nice_name: Option<String>,
    /// `(permitted, effective)`; the root zygote refuses any non-zero value from system_server.
    pub capabilities: Option<(i64, i64)>,
    pub se_info: Option<String>,
    pub rlimits: Vec<[i32; 3]>,
    pub invoke_with: Option<String>,
    pub package_name: Option<String>,
    /// The class name and its arguments (`mRemainingArgs`), e.g.
    /// `["android.app.ActivityThread", "seq=114"]`.
    pub remaining_args: Vec<String>,
    pub instruction_set: Option<String>,
    pub app_data_dir: Option<String>,
    pub start_child_zygote: bool,
    pub is_top_app: bool,
    pub disabled_compat_changes: Option<Vec<i64>>,
    pub pkg_data_info_list: Option<Vec<String>>,
    pub allowlisted_data_info_list: Option<Vec<String>>,
    pub bind_mount_app_storage_dirs: bool,
    pub bind_mount_app_data_dirs: bool,
    pub bind_mount_sysprop_overrides: bool,
}

impl SpawnRequest {
    /// `seq=<n>` from the remaining args, as `ActivityThread.main` finds it.
    pub fn start_seq(&self) -> Option<i64> {
        self.remaining_args
            .iter()
            .rev()
            .find_map(|a| a.strip_prefix(PROC_START_SEQ_IDENT))
            .and_then(|s| s.parse().ok())
    }
    /// The `mRemainingArgs[0]` class (`android.app.ActivityThread` for an app).
    pub fn start_class(&self) -> Option<&str> {
        self.remaining_args.first().map(String::as_str)
    }
    /// The `(package, uuid, inode)` triples of `--pkg-data-info-map`.
    pub fn pkg_data_info(&self) -> Vec<DataInfo> {
        triples(self.pkg_data_info_list.as_deref())
    }
    pub fn allowlisted_data_info(&self) -> Vec<DataInfo> {
        triples(self.allowlisted_data_info_list.as_deref())
    }
}

fn triples(l: Option<&[String]>) -> Vec<DataInfo> {
    l.unwrap_or(&[])
        .chunks_exact(3)
        .map(|c| {
            (
                c[0].clone(),
                if c[1] == "null" { None } else { Some(c[1].clone()) },
                c[2].parse().unwrap_or(0),
            )
        })
        .collect()
}

/// What a command asks of the zygote, in `ZygoteConnection.processCommand`'s precedence
/// (ZygoteConnection.java:119-182).
#[derive(Debug, Clone, PartialEq)]
pub enum ZygoteRequest {
    /// `--boot-completed`: reply `int32 0`.
    BootCompleted,
    /// `--query-abi-list`: reply `int32 len` + ASCII (`"arm64-v8a,..."`).
    QueryAbiList,
    /// `--get-pid`: reply `int32 len` + ASCII decimal pid.
    GetPid,
    /// `--usap-pool-enabled=<bool>`: reply `int32 0`.
    UsapPoolEnabled(bool),
    /// `--set-api-denylist-exemptions <a> <b> ...`: reply `int32 0`.
    SetApiDenylistExemptions(Vec<String>),
    /// `--hidden-api-log-sampling-rate=` / `--hidden-api-statslog-sampling-rate=` (-1 = not given):
    /// reply `int32 0`.
    HiddenApiSamplingRates { log: i32, statslog: i32 },
    /// `--preload-default`: reply `int32 1` if the preload had already happened, else `0`.
    PreloadDefault,
    /// `--preload-app <base64(ApplicationInfo parcel)>` (app zygote only): reply `int32 0` on
    /// success.
    PreloadApp(String),
    /// Everything else: fork. Reply `int32 pid` + `boolean usingWrapper`.
    Spawn(Box<SpawnRequest>),
}

fn val(arg: &str) -> &str {
    &arg[arg.find('=').map(|i| i + 1).unwrap_or(0)..]
}

fn list(arg: &str) -> Vec<String> {
    // Java `String.split(",")`: "" gives [""]; otherwise trailing empty strings are dropped.
    let v = val(arg);
    if v.is_empty() {
        return vec![String::new()];
    }
    let mut out: Vec<String> = v.split(',').map(str::to_owned).collect();
    while out.last().is_some_and(|s| s.is_empty()) {
        out.pop();
    }
    out
}

fn bad(msg: &str) -> ZygoteError {
    ZygoteError::Protocol(msg.to_owned())
}

fn parse_i32(s: &str) -> ZResult<i32> {
    s.parse::<i32>().map_err(|_| ZygoteError::Protocol(format!("NumberFormatException: {s:?}")))
}

fn parse_i64(s: &str) -> ZResult<i64> {
    s.parse::<i64>().map_err(|_| ZygoteError::Protocol(format!("NumberFormatException: {s:?}")))
}

/// `Long.decode`: optional sign, then `0x`/`0X`/`#` hex, leading `0` octal, else decimal.
pub fn long_decode(s: &str) -> ZResult<i64> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (radix, digits) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (16, r)
    } else if let Some(r) = rest.strip_prefix('#') {
        (16, r)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (8, &rest[1..])
    } else {
        (10, rest)
    };
    let v = i128::from_str_radix(digits, radix).map_err(|_| bad("NumberFormatException (Long.decode)"))?;
    let v = if neg { -v } else { v };
    i64::try_from(v).map_err(|_| bad("NumberFormatException (Long.decode range)"))
}

/// Port of `ZygoteArguments.parseArgs` (ZygoteArguments.java:130-380) plus the dispatch order of
/// `ZygoteConnection.processCommand`.
pub fn parse_request(args: &[String]) -> ZResult<ZygoteRequest> {
    let argc = args.len();
    let mut r = SpawnRequest::default();
    let mut uid_specified = false;
    let mut gid_specified = false;
    let mut sdk_specified = false;
    let mut seinfo_specified = false;
    let mut caps_specified = false;
    let mut seen_runtime_args = false;
    let mut expect_runtime_args = true;
    let mut abi_list_query = false;
    let mut pid_query = false;
    let mut boot_completed = false;
    let mut preload_default = false;
    let mut preload_app: Option<String> = None;
    let mut usap_status: Option<bool> = None;
    let mut denylist: Option<Vec<String>> = None;
    let mut log_rate = -1;
    let mut statslog_rate = -1;
    let mut unprocessed: Option<&str> = None;

    let mut cur = 0usize;
    while cur < argc {
        let arg = args[cur].as_str();
        if arg == "--" {
            cur += 1;
            break;
        } else if arg.starts_with("--setuid=") {
            if uid_specified {
                return Err(bad("Duplicate arg specified"));
            }
            uid_specified = true;
            r.uid = Some(parse_i32(val(arg))?);
        } else if arg.starts_with("--setgid=") {
            if gid_specified {
                return Err(bad("Duplicate arg specified"));
            }
            gid_specified = true;
            r.gid = Some(parse_i32(val(arg))?);
        } else if arg.starts_with("--target-sdk-version=") {
            if sdk_specified {
                return Err(bad("Duplicate target-sdk-version specified"));
            }
            sdk_specified = true;
            r.target_sdk_version = Some(parse_i32(val(arg))?);
        } else if arg == "--runtime-args" {
            seen_runtime_args = true;
        } else if arg.starts_with("--runtime-flags=") {
            r.runtime_flags = parse_i32(val(arg))?;
        } else if arg.starts_with("--seinfo=") {
            if seinfo_specified {
                return Err(bad("Duplicate arg specified"));
            }
            seinfo_specified = true;
            r.se_info = Some(val(arg).to_owned());
        } else if arg.starts_with("--capabilities=") {
            if caps_specified {
                return Err(bad("Duplicate arg specified"));
            }
            caps_specified = true;
            let mut it = val(arg).splitn(2, ',');
            let first = it.next().unwrap_or("");
            match it.next() {
                None => {
                    let e = long_decode(first)?;
                    r.capabilities = Some((e, e));
                }
                Some(second) => r.capabilities = Some((long_decode(first)?, long_decode(second)?)),
            }
        } else if arg.starts_with("--rlimit=") {
            let l = list(arg);
            if l.len() != 3 {
                return Err(bad("--rlimit= should have 3 comma-delimited ints"));
            }
            r.rlimits.push([parse_i32(&l[0])?, parse_i32(&l[1])?, parse_i32(&l[2])?]);
        } else if arg.starts_with("--setgroups=") {
            if r.gids.is_some() {
                return Err(bad("Duplicate arg specified"));
            }
            r.gids = Some(list(arg).iter().map(|s| parse_i32(s)).collect::<ZResult<Vec<_>>>()?);
        } else if arg == "--invoke-with" {
            if r.invoke_with.is_some() {
                return Err(bad("Duplicate arg specified"));
            }
            cur += 1;
            r.invoke_with = Some(args.get(cur).ok_or_else(|| bad("--invoke-with requires argument"))?.clone());
        } else if arg.starts_with("--nice-name=") {
            if r.nice_name.is_some() {
                return Err(bad("Duplicate arg specified"));
            }
            r.nice_name = Some(val(arg).to_owned());
        } else if arg == "--mount-external-default" {
            r.mount_external = MountExternal::Default;
        } else if arg == "--mount-external-installer" {
            r.mount_external = MountExternal::Installer;
        } else if arg == "--mount-external-pass-through" {
            r.mount_external = MountExternal::PassThrough;
        } else if arg == "--mount-external-android-writable" {
            r.mount_external = MountExternal::AndroidWritable;
        } else if arg == "--query-abi-list" {
            abi_list_query = true;
        } else if arg == "--get-pid" {
            pid_query = true;
        } else if arg == "--boot-completed" {
            boot_completed = true;
        } else if arg.starts_with("--instruction-set=") {
            r.instruction_set = Some(val(arg).to_owned());
        } else if arg.starts_with("--app-data-dir=") {
            r.app_data_dir = Some(val(arg).to_owned());
        } else if arg == "--preload-app" {
            cur += 1;
            preload_app = Some(args.get(cur).ok_or_else(|| bad("--preload-app requires argument"))?.clone());
        } else if arg == "--preload-default" {
            preload_default = true;
            expect_runtime_args = false;
        } else if arg == "--start-child-zygote" {
            r.start_child_zygote = true;
        } else if arg == "--set-api-denylist-exemptions" {
            denylist = Some(args[cur + 1..].to_vec());
            cur = argc;
            expect_runtime_args = false;
            break;
        } else if arg.starts_with("--hidden-api-log-sampling-rate=") {
            log_rate = parse_i32(val(arg))?;
            expect_runtime_args = false;
        } else if arg.starts_with("--hidden-api-statslog-sampling-rate=") {
            statslog_rate = parse_i32(val(arg))?;
            expect_runtime_args = false;
        } else if arg.starts_with("--package-name=") {
            if r.package_name.is_some() {
                return Err(bad("Duplicate arg specified"));
            }
            r.package_name = Some(val(arg).to_owned());
        } else if arg.starts_with("--usap-pool-enabled=") {
            usap_status = Some(val(arg).eq_ignore_ascii_case("true"));
            expect_runtime_args = false;
        } else if arg.starts_with("--is-top-app") {
            r.is_top_app = true;
        } else if arg.starts_with("--disabled-compat-changes=") {
            if r.disabled_compat_changes.is_some() {
                return Err(bad("Duplicate arg specified"));
            }
            r.disabled_compat_changes =
                Some(list(arg).iter().map(|s| parse_i64(s)).collect::<ZResult<Vec<_>>>()?);
        } else if arg.starts_with("--pkg-data-info-map") {
            r.pkg_data_info_list = Some(list(arg));
        } else if arg.starts_with("--allowlisted-data-info-map") {
            r.allowlisted_data_info_list = Some(list(arg));
        } else if arg == "--bind-mount-storage-dirs" {
            r.bind_mount_app_storage_dirs = true;
        } else if arg == "--bind-mount-data-dirs" {
            r.bind_mount_app_data_dirs = true;
        } else if arg == "--bind-mount-sysprop-overrides" {
            r.bind_mount_sysprop_overrides = true;
        } else {
            unprocessed = Some(arg);
            break;
        }
        cur += 1;
    }

    // The same four-way split as ZygoteArguments.java:353-385.
    if boot_completed || abi_list_query || pid_query || preload_app.is_some() {
        if argc > cur {
            return Err(bad("Unexpected arguments after a control command"));
        }
    } else if expect_runtime_args {
        if !seen_runtime_args {
            return Err(ZygoteError::Protocol(format!(
                "Unexpected argument : {}",
                unprocessed.unwrap_or("")
            )));
        }
        let mut rem: Vec<String> = Vec::new();
        if let Some(u) = unprocessed {
            rem.push(u.to_owned());
            rem.extend(args[cur + 1..].iter().cloned());
        } else {
            rem.extend(args[cur..].iter().cloned());
        }
        r.remaining_args = rem;
    }

    if r.start_child_zygote && !r.remaining_args.iter().any(|a| a.starts_with("--zygote-socket=")) {
        return Err(bad("--start-child-zygote specified without --zygote-socket="));
    }

    // ZygoteConnection.processCommand's order.
    if boot_completed {
        return Ok(ZygoteRequest::BootCompleted);
    }
    if abi_list_query {
        return Ok(ZygoteRequest::QueryAbiList);
    }
    if pid_query {
        return Ok(ZygoteRequest::GetPid);
    }
    if let Some(on) = usap_status {
        return Ok(ZygoteRequest::UsapPoolEnabled(on));
    }
    if let Some(d) = denylist {
        return Ok(ZygoteRequest::SetApiDenylistExemptions(d));
    }
    if log_rate != -1 || statslog_rate != -1 {
        return Ok(ZygoteRequest::HiddenApiSamplingRates { log: log_rate, statslog: statslog_rate });
    }
    if preload_default {
        return Ok(ZygoteRequest::PreloadDefault);
    }
    if let Some(p) = preload_app {
        return Ok(ZygoteRequest::PreloadApp(p));
    }
    Ok(ZygoteRequest::Spawn(Box::new(r)))
}

/// `Zygote.applyUidSecurityPolicy` + the capabilities refusal (ZygoteConnection.java:184-192,
/// Zygote.java:1017): what a root zygote does to a spawn request from `peer_uid`.
pub fn check_spawn_security(r: &mut SpawnRequest, peer_uid: u32, peer_gid: u32) -> ZResult<()> {
    if let Some((p, e)) = r.capabilities {
        if p != 0 || e != 0 {
            return Err(ZygoteError::Protocol(format!(
                "Client may not specify capabilities: permitted=0x{p:x}, effective=0x{e:x}"
            )));
        }
    }
    let min_child_uid = if peer_uid == SYSTEM_UID { SYSTEM_UID as i32 } else { 0 };
    if let Some(u) = r.uid {
        if u < min_child_uid {
            return Err(bad("System UID may not launch process with UID < 1000"));
        }
    } else {
        r.uid = Some(peer_uid as i32);
    }
    if r.gid.is_none() {
        r.gid = Some(peer_gid as i32);
    }
    // Zygote.applyInvokeWithSecurityPolicy (Zygote.java:1092)
    if r.invoke_with.is_some()
        && peer_uid != 0
        && (r.runtime_flags
            & (runtime_flags::DEBUG_ENABLE_JDWP | runtime_flags::DEBUG_ENABLE_PTRACE))
            == 0
    {
        return Err(bad("Peer is permitted to specify an explicit invoke-with wrapper command only for debuggable applications."));
    }
    Ok(())
}

// ---- the client ------------------------------------------------------------------------------

/// `Process.ProcessStartResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnResult {
    pub pid: i32,
    pub using_wrapper: bool,
}

/// A session with a zygote (`ZygoteProcess.ZygoteState`): one socket, used for one command at a
/// time.
pub struct ZygoteClient {
    stream: UnixStream,
    abi_list: Vec<String>,
}

impl ZygoteClient {
    /// Connects to `/dev/socket/zygote`-style path and does the `--query-abi-list` handshake that
    /// `ZygoteState.connect` does (:185, :386). The connecting process must run as uid 1000
    /// (`ZygoteConnection` constructor, ZygoteConnection.java:96).
    pub fn connect_path(path: impl AsRef<Path>) -> ZResult<Self> {
        Self::from_stream(UnixStream::connect(path)?)
    }

    /// Connects to a child zygote's abstract-namespace socket (`LocalSocketAddress(name)` with
    /// the default ABSTRACT namespace, as `startChildZygote` creates them).
    pub fn connect_abstract(name: &str) -> ZResult<Self> {
        use std::os::linux::net::SocketAddrExt;
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
        Self::from_stream(UnixStream::connect_addr(&addr)?)
    }

    pub fn from_stream(stream: UnixStream) -> ZResult<Self> {
        let mut c = ZygoteClient { stream, abi_list: Vec::new() };
        c.abi_list = c.query_abi_list()?;
        Ok(c)
    }

    pub fn abi_list(&self) -> &[String] {
        &self.abi_list
    }

    /// `ZygoteState.matches(abi)`.
    pub fn supports_abi(&self, abi: &str) -> bool {
        self.abi_list.iter().any(|a| a == abi)
    }

    pub fn set_timeout(&self, t: Option<std::time::Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(t)?;
        self.stream.set_write_timeout(t)
    }

    fn send_args(&mut self, args: &[&str]) -> ZResult<()> {
        let v: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.stream.write_all(&encode_command(&v)?)?;
        self.stream.flush()?;
        Ok(())
    }

    fn read_i32(&mut self) -> ZResult<i32> {
        let mut b = [0u8; 4];
        self.stream.read_exact(&mut b)?;
        Ok(i32::from_be_bytes(b))
    }

    fn read_len_prefixed_ascii(&mut self) -> ZResult<String> {
        let n = self.read_i32()?;
        if !(0..=1 << 20).contains(&n) {
            return Err(bad("bad length-prefixed reply"));
        }
        let mut b = vec![0u8; n as usize];
        self.stream.read_exact(&mut b)?;
        String::from_utf8(b).map_err(|_| bad("non-ASCII reply"))
    }

    /// `--query-abi-list`: `int32 N` + N ASCII bytes, comma separated.
    pub fn query_abi_list(&mut self) -> ZResult<Vec<String>> {
        self.send_args(&["--query-abi-list"])?;
        let s = self.read_len_prefixed_ascii()?;
        Ok(s.split(',').map(str::to_owned).collect())
    }

    /// `--get-pid` (ZygoteProcess.getZygotePid).
    pub fn get_pid(&mut self) -> ZResult<i32> {
        self.send_args(&["--get-pid"])?;
        self.read_len_prefixed_ascii()?.parse().map_err(|_| bad("bad pid reply"))
    }

    /// `--boot-completed`.
    pub fn boot_completed(&mut self) -> ZResult<()> {
        self.send_args(&["--boot-completed"])?;
        self.read_i32().map(|_| ())
    }

    /// `--preload-default`: true if this call did the preload (reply 0).
    pub fn preload_default(&mut self) -> ZResult<bool> {
        self.send_args(&["--preload-default"])?;
        Ok(self.read_i32()? == 0)
    }

    /// `--hidden-api-log-sampling-rate=<rate>`; returns the status int (0 = ok).
    pub fn set_hidden_api_log_sampling_rate(&mut self, rate: i32) -> ZResult<i32> {
        self.send_args(&[&format!("--hidden-api-log-sampling-rate={rate}")])?;
        self.read_i32()
    }

    /// `--set-api-denylist-exemptions a b ...` (ZygoteProcess.java:944-975).
    pub fn set_api_denylist_exemptions(&mut self, exemptions: &[String]) -> ZResult<i32> {
        let mut v = vec!["--set-api-denylist-exemptions".to_owned()];
        v.extend(exemptions.iter().cloned());
        self.stream.write_all(&encode_command(&v)?)?;
        self.stream.flush()?;
        self.read_i32()
    }

    /// `--preload-app <base64>` to an app zygote (`ZygoteProcess.preloadApp`, :1143): `parcel`
    /// is the marshalled `ApplicationInfo.writeToParcel(parcel, 0)` bytes. True on reply 0.
    pub fn preload_app(&mut self, app_info_parcel: &[u8]) -> ZResult<bool> {
        let b64 = base64_encode(app_info_parcel);
        let v = vec!["--preload-app".to_owned(), b64];
        self.stream.write_all(&encode_command(&v)?)?;
        self.stream.flush()?;
        Ok(self.read_i32()? == 0)
    }

    /// Sends an argument list and reads the `int32 pid` + `boolean usingWrapper` reply
    /// (`attemptZygoteSendArgsAndGetResult`, ZygoteProcess.java:464). A negative pid is
    /// `ZygoteStartFailedEx("fork() failed")`.
    pub fn spawn_args(&mut self, args: &[String]) -> ZResult<SpawnResult> {
        self.stream.write_all(&encode_command(args)?)?;
        self.stream.flush()?;
        let pid = self.read_i32()?;
        let mut b = [0u8; 1];
        self.stream.read_exact(&mut b)?;
        if pid < 0 {
            return Err(ZygoteError::StartFailed("fork() failed".into()));
        }
        Ok(SpawnResult { pid, using_wrapper: b[0] != 0 })
    }

    pub fn spawn(&mut self, s: &AppSpawn) -> ZResult<SpawnResult> {
        self.spawn_args(&s.to_args())
    }
}

// ---- USAP pool (optional fast path) ----------------------------------------------------------

/// `ZygoteProcess.INVALID_USAP_FLAGS` (ZygoteProcess.java:558): argument prefixes a USAP cannot
/// handle.
pub const INVALID_USAP_FLAGS: &[&str] = &[
    "--query-abi-list",
    "--get-pid",
    "--preload-default",
    "--preload-package",
    "--preload-app",
    "--start-child-zygote",
    "--set-api-denylist-exemptions",
    "--hidden-api-log-sampling-rate",
    "--hidden-api-statslog-sampling-rate",
    "--invoke-with",
];

/// `commandSupportedByUsap` without the `wrap.<nice-name>` system property check (the caller
/// must also refuse when that property is set).
pub fn command_supported_by_usap(args: &[String]) -> bool {
    !args.iter().any(|a| INVALID_USAP_FLAGS.iter().any(|f| a.starts_with(f)))
}

/// `policySpecifiesUsapPoolLaunch` (ZygoteProcess.java:548).
pub fn policy_specifies_usap_pool_launch(policy_flags: i32) -> bool {
    policy_flags & (policy::SYSTEM_PROCESS | policy::LATENCY_SENSITIVE) == policy::LATENCY_SENSITIVE
}

/// `attemptUsapSendArgsAndGetResult` (ZygoteProcess.java:493): a fresh connection to the USAP
/// pool socket per launch, same command text, reply is just `int32 pid` (no wrapper flag; the
/// connection is closed after).
pub fn spawn_via_usap(stream: UnixStream, args: &[String]) -> ZResult<SpawnResult> {
    let mut s = stream;
    s.write_all(&encode_command(args)?)?;
    s.flush()?;
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    let pid = i32::from_be_bytes(b);
    if pid < 0 {
        return Err(ZygoteError::StartFailed("USAP specialization failed".into()));
    }
    Ok(SpawnResult { pid, using_wrapper: false })
}

// ---- the fake server -------------------------------------------------------------------------

/// A zygote for tests: answers the control commands and hands every spawn request to a closure
/// that returns the pid to report.
pub struct FakeZygote {
    pub abi_list: String,
    pub zygote_pid: i32,
    /// Uid/gid of the connecting peer for the security policy (system_server = 1000/1000).
    pub peer_uid: u32,
    pub peer_gid: u32,
    /// Becomes true after `--preload-default` has been served once.
    pub preloaded: bool,
    pub boot_completed: bool,
    pub requests: Vec<ZygoteRequest>,
}

impl FakeZygote {
    pub fn new(abi_list: &str) -> Self {
        FakeZygote {
            abi_list: abi_list.to_owned(),
            zygote_pid: 1234,
            peer_uid: SYSTEM_UID,
            peer_gid: SYSTEM_UID,
            preloaded: false,
            boot_completed: false,
            requests: Vec::new(),
        }
    }

    /// Serves one connection until EOF. `fork` receives each (security-checked) spawn request
    /// and returns the pid to report (negative = failure).
    pub fn serve<S: Read + Write>(
        &mut self,
        stream: S,
        mut fork: impl FnMut(&SpawnRequest) -> i32,
    ) -> ZResult<()> {
        let mut rd = BufReader::new(stream);
        loop {
            let Some(args) = read_command(&mut rd)? else {
                return Ok(());
            };
            let req = parse_request(&args)?;
            self.requests.push(req.clone());
            let out = rd.get_mut();
            match req {
                ZygoteRequest::QueryAbiList => {
                    write_len_prefixed(out, self.abi_list.as_bytes())?;
                }
                ZygoteRequest::GetPid => {
                    write_len_prefixed(out, self.zygote_pid.to_string().as_bytes())?;
                }
                ZygoteRequest::BootCompleted => {
                    self.boot_completed = true;
                    out.write_all(&0i32.to_be_bytes())?;
                }
                ZygoteRequest::PreloadDefault => {
                    let already = self.preloaded;
                    self.preloaded = true;
                    out.write_all(&(already as i32).to_be_bytes())?;
                }
                ZygoteRequest::UsapPoolEnabled(_)
                | ZygoteRequest::SetApiDenylistExemptions(_)
                | ZygoteRequest::HiddenApiSamplingRates { .. }
                | ZygoteRequest::PreloadApp(_) => {
                    out.write_all(&0i32.to_be_bytes())?;
                }
                ZygoteRequest::Spawn(mut s) => {
                    check_spawn_security(&mut s, self.peer_uid, self.peer_gid)?;
                    let pid = fork(&s);
                    out.write_all(&pid.to_be_bytes())?;
                    out.write_all(&[s.invoke_with.is_some() as u8])?;
                }
            }
            out.flush()?;
        }
    }
}

fn write_len_prefixed(w: &mut impl Write, b: &[u8]) -> io::Result<()> {
    w.write_all(&(b.len() as i32).to_be_bytes())?;
    w.write_all(b)
}

// ---- base64 (for --preload-app) --------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `Base64.getEncoder().encodeToString` (RFC 4648, padded, no line breaks).
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

/// `Base64.getDecoder().decode` (strict: padded, no whitespace).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    let mut q: VecDeque<u8> = b.iter().copied().collect();
    while !q.is_empty() {
        let mut n = 0u32;
        let mut pad = 0;
        for i in 0..4 {
            let c = q.pop_front()?;
            let v = if c == b'=' {
                if q.len() > 3 - i {
                    return None;
                }
                pad += 1;
                0
            } else {
                if pad > 0 {
                    return None;
                }
                B64.iter().position(|&x| x == c)? as u32
            };
            n = n << 6 | v;
        }
        if pad > 2 {
            return None;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> AppSpawn {
        let mut a = AppSpawn::app(
            "org.fdroid.fdroid",
            "org.fdroid.fdroid",
            10123,
            vec![50123, 20123, 1010123, 9997],
            runtime_flags::PROFILEABLE | runtime_flags::GWP_ASAN_LEVEL_DEFAULT,
            MountExternal::Default,
            35,
            "default:targetSdkVersion=35:complete",
            "arm64-v8a",
            "arm64",
            "/data/user/0/org.fdroid.fdroid",
            114,
        );
        a.is_top_app = true;
        a.pkg_data_info_map = vec![("org.fdroid.fdroid".into(), Some("null".into()), 25)];
        a.bind_mount_app_storage_dirs = true;
        a.bind_mount_app_data_dirs = true;
        a.disabled_compat_changes = vec![1, 2];
        a
    }

    #[test]
    fn golden_command_for_a_normal_app() {
        // ZygoteProcess.startViaZygote order (ZygoteProcess.java:690-800); uid/gid pairs as
        // ProcessList.startProcess passes them (`uid, uid`).
        let cmd = String::from_utf8(sample().to_command().unwrap()).unwrap();
        let expected = "\
19
--runtime-args
--setuid=10123
--setgid=10123
--runtime-flags=23068672
--mount-external-default
--target-sdk-version=35
--setgroups=50123,20123,1010123,9997
--nice-name=org.fdroid.fdroid
--seinfo=default:targetSdkVersion=35:complete
--instruction-set=arm64
--app-data-dir=/data/user/0/org.fdroid.fdroid
--package-name=org.fdroid.fdroid
--is-top-app
--pkg-data-info-map=org.fdroid.fdroid,null,25
--bind-mount-storage-dirs
--bind-mount-data-dirs
--disabled-compat-changes=1,2
android.app.ActivityThread
seq=114
";
        // count: runtime-args, setuid, setgid, runtime-flags, mount, sdk, groups, nice, seinfo,
        // isa, data dir, package, top app, pkg map, storage, data, compat, class, seq = 19
        assert_eq!(cmd, expected);
        // PROFILEABLE (1<<24) | GWP_ASAN_LEVEL_DEFAULT (3<<21)
        assert_eq!(runtime_flags::PROFILEABLE | runtime_flags::GWP_ASAN_LEVEL_DEFAULT, 23068672);
    }

    #[test]
    fn minimal_command_bytes() {
        let a = AppSpawn {
            process_class: "android.app.ActivityThread".into(),
            nice_name: None,
            uid: 10001,
            gid: 10001,
            gids: vec![],
            runtime_flags: 0,
            mount_external: MountExternal::None,
            target_sdk_version: 33,
            se_info: None,
            abi: "x86_64".into(),
            instruction_set: None,
            app_data_dir: None,
            invoke_with: None,
            start_child_zygote: false,
            package_name: None,
            is_top_app: false,
            disabled_compat_changes: vec![],
            pkg_data_info_map: vec![],
            allowlisted_data_info_list: vec![],
            bind_mount_app_data_dirs: false,
            bind_mount_app_storage_dirs: false,
            bind_mount_override_sysprops: false,
            extra_args: vec!["seq=7".into()],
        };
        assert_eq!(
            a.to_command().unwrap(),
            b"7\n--runtime-args\n--setuid=10001\n--setgid=10001\n--runtime-flags=0\n--target-sdk-version=33\nandroid.app.ActivityThread\nseq=7\n"
                .as_slice()
        );
    }

    #[test]
    fn embedded_control_characters_are_refused() {
        for bad in ["a\nb", "a\rb", "a\0b"] {
            let e = encode_command(&[bad.to_owned()]).unwrap_err();
            assert!(matches!(e, ZygoteError::StartFailed(_)));
        }
    }

    #[test]
    fn invoke_with_and_child_zygote_args() {
        let mut a = sample();
        a.invoke_with = Some("/system/bin/logwrapper /data/app/x/lib/wrap.sh".into());
        let args = a.to_args();
        let i = args.iter().position(|x| x == "--invoke-with").unwrap();
        assert_eq!(args[i + 1], "/system/bin/logwrapper /data/app/x/lib/wrap.sh");
        let c = AppSpawn::child_zygote(
            "com.android.internal.os.WebViewZygoteInit",
            "webview_zygote",
            WEBVIEW_ZYGOTE_UID,
            WEBVIEW_ZYGOTE_UID,
            vec![50123],
            0,
            "webview_zygote",
            "arm64-v8a",
            "arm64-v8a,armeabi-v7a",
            None,
            FIRST_ISOLATED_UID,
            i32::MAX,
            "com.android.internal.os.WebViewZygoteInit/00000000-0000-0000-0000-000000000000",
        );
        let a = c.to_args();
        assert!(a.contains(&"--start-child-zygote".to_string()));
        assert!(a.contains(&"--bind-mount-data-dirs".to_string()));
        assert!(!a.contains(&"--bind-mount-storage-dirs".to_string()));
        assert_eq!(a[a.len() - 4], format!("--zygote-socket={}", "com.android.internal.os.WebViewZygoteInit/00000000-0000-0000-0000-000000000000"));
        assert_eq!(a.last().unwrap(), "--uid-range-end=2147483647");
        match parse_request(&a).unwrap() {
            ZygoteRequest::Spawn(s) => assert!(s.start_child_zygote),
            _ => panic!(),
        }
    }

    #[test]
    fn parse_back_what_was_built() {
        let a = sample();
        let ZygoteRequest::Spawn(s) = parse_request(&a.to_args()).unwrap() else { panic!() };
        assert_eq!(s.uid, Some(10123));
        assert_eq!(s.gid, Some(10123));
        assert_eq!(s.gids, Some(vec![50123, 20123, 1010123, 9997]));
        assert_eq!(s.runtime_flags, 23068672);
        assert_eq!(s.mount_external, MountExternal::Default);
        assert_eq!(s.target_sdk_version, Some(35));
        assert_eq!(s.nice_name.as_deref(), Some("org.fdroid.fdroid"));
        assert_eq!(s.se_info.as_deref(), Some("default:targetSdkVersion=35:complete"));
        assert_eq!(s.instruction_set.as_deref(), Some("arm64"));
        assert_eq!(s.app_data_dir.as_deref(), Some("/data/user/0/org.fdroid.fdroid"));
        assert_eq!(s.package_name.as_deref(), Some("org.fdroid.fdroid"));
        assert!(s.is_top_app && s.bind_mount_app_data_dirs && s.bind_mount_app_storage_dirs);
        assert_eq!(s.disabled_compat_changes, Some(vec![1, 2]));
        assert_eq!(s.pkg_data_info(), vec![("org.fdroid.fdroid".to_string(), None, 25)]);
        assert_eq!(s.remaining_args, vec!["android.app.ActivityThread", "seq=114"]);
        assert_eq!(s.start_seq(), Some(114));
        assert_eq!(s.start_class(), Some("android.app.ActivityThread"));
    }

    #[test]
    fn parser_rejects_what_java_rejects() {
        let p = |v: &[&str]| parse_request(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(p(&["--setuid=1", "--setuid=2", "--runtime-args", "x"]).is_err()); // duplicate
        assert!(p(&["--setuid=1", "x"]).is_err()); // no --runtime-args
        assert!(p(&["--runtime-args", "--rlimit=1,2", "x"]).is_err());
        assert!(p(&["--runtime-args", "--setuid=abc", "x"]).is_err());
        assert!(p(&["--query-abi-list", "extra"]).is_err());
        assert!(p(&["--runtime-args", "--start-child-zygote", "x"]).is_err()); // no socket arg
        assert_eq!(p(&["--query-abi-list"]).unwrap(), ZygoteRequest::QueryAbiList);
        assert_eq!(p(&["--get-pid"]).unwrap(), ZygoteRequest::GetPid);
        assert_eq!(p(&["--boot-completed"]).unwrap(), ZygoteRequest::BootCompleted);
        assert_eq!(p(&["--preload-default"]).unwrap(), ZygoteRequest::PreloadDefault);
        assert_eq!(
            p(&["--set-api-denylist-exemptions", "La;->b", "Lc;->d"]).unwrap(),
            ZygoteRequest::SetApiDenylistExemptions(vec!["La;->b".into(), "Lc;->d".into()])
        );
        assert_eq!(
            p(&["--hidden-api-log-sampling-rate=256"]).unwrap(),
            ZygoteRequest::HiddenApiSamplingRates { log: 256, statslog: -1 }
        );
        assert_eq!(p(&["--usap-pool-enabled=true"]).unwrap(), ZygoteRequest::UsapPoolEnabled(true));
        // capabilities and rlimits parse; Long.decode forms
        let ZygoteRequest::Spawn(s) =
            p(&["--runtime-args", "--capabilities=0x10,0x20", "--rlimit=7,1,2", "--rlimit=8,3,4", "c"]).unwrap()
        else {
            panic!()
        };
        assert_eq!(s.capabilities, Some((16, 32)));
        assert_eq!(s.rlimits, vec![[7, 1, 2], [8, 3, 4]]);
        assert_eq!(long_decode("010").unwrap(), 8);
        assert_eq!(long_decode("#ff").unwrap(), 255);
        assert_eq!(long_decode("-0x1").unwrap(), -1);
        assert_eq!(long_decode("7").unwrap(), 7);
    }

    #[test]
    fn framing_reader() {
        let mut data: &[u8] = b"2\n--query-abi-list\nignored?\n1\n--get-pid\n";
        let first = read_command(&mut data).unwrap().unwrap();
        assert_eq!(first, vec!["--query-abi-list", "ignored?"]);
        assert_eq!(read_command(&mut data).unwrap().unwrap(), vec!["--get-pid"]);
        assert!(read_command(&mut data).unwrap().is_none());
        assert!(read_command(&mut &b"0\n"[..]).is_err());
        assert!(read_command(&mut &b"3\na\nb\n"[..]).is_err());
        assert!(read_command(&mut &b"99999\n"[..]).is_err());
    }

    #[test]
    fn socketpair_round_trip_with_the_fake_zygote() {
        let (client_end, server_end) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut z = FakeZygote::new("arm64-v8a,armeabi-v7a");
            let mut seen = Vec::new();
            z.serve(server_end, |req| {
                seen.push(req.clone());
                4242
            })
            .unwrap();
            (z, seen)
        });

        let mut c = ZygoteClient::from_stream(client_end).unwrap();
        assert_eq!(c.abi_list(), ["arm64-v8a", "armeabi-v7a"]);
        assert!(c.supports_abi("arm64-v8a"));
        assert!(!c.supports_abi("x86_64"));
        assert_eq!(c.get_pid().unwrap(), 1234);
        assert!(c.preload_default().unwrap()); // first time: did the work
        assert!(!c.preload_default().unwrap()); // second time: already done
        assert_eq!(c.set_hidden_api_log_sampling_rate(0x100).unwrap(), 0);
        assert_eq!(c.set_api_denylist_exemptions(&["Lfoo;->bar".to_string()]).unwrap(), 0);
        c.boot_completed().unwrap();
        let r = c.spawn(&sample()).unwrap();
        assert_eq!(r, SpawnResult { pid: 4242, using_wrapper: false });
        // a debuggable app with a wrapper
        let mut dbg = sample();
        dbg.runtime_flags |= runtime_flags::DEBUG_ENABLE_JDWP;
        dbg.invoke_with = Some("/system/bin/logwrapper /x/wrap.sh".into());
        assert_eq!(c.spawn(&dbg).unwrap(), SpawnResult { pid: 4242, using_wrapper: true });
        drop(c);

        let (z, seen) = server.join().unwrap();
        assert!(z.boot_completed && z.preloaded);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].start_seq(), Some(114));
        assert_eq!(seen[0].uid, Some(10123));
        assert!(matches!(z.requests[0], ZygoteRequest::QueryAbiList));
    }

    #[test]
    fn fork_failure_surfaces_as_start_failed() {
        let (client_end, server_end) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            FakeZygote::new("x86_64").serve(server_end, |_| -1).unwrap();
        });
        let mut c = ZygoteClient::from_stream(client_end).unwrap();
        let e = c.spawn(&sample()).unwrap_err();
        assert!(matches!(e, ZygoteError::StartFailed(m) if m == "fork() failed"));
        drop(c);
        server.join().unwrap();
    }

    #[test]
    fn security_policy_of_the_root_zygote() {
        let mut s = SpawnRequest { uid: Some(999), ..Default::default() };
        assert!(check_spawn_security(&mut s, SYSTEM_UID, SYSTEM_UID).is_err());
        let mut s = SpawnRequest { capabilities: Some((1, 0)), uid: Some(10000), ..Default::default() };
        assert!(check_spawn_security(&mut s, SYSTEM_UID, SYSTEM_UID).is_err());
        let mut s = SpawnRequest::default();
        check_spawn_security(&mut s, SYSTEM_UID, 1001).unwrap();
        assert_eq!((s.uid, s.gid), (Some(1000), Some(1001)));
        let mut s = SpawnRequest { invoke_with: Some("w".into()), uid: Some(10000), ..Default::default() };
        assert!(check_spawn_security(&mut s, SYSTEM_UID, SYSTEM_UID).is_err());
        s.runtime_flags = runtime_flags::DEBUG_ENABLE_PTRACE;
        check_spawn_security(&mut s, SYSTEM_UID, SYSTEM_UID).unwrap();
    }

    #[test]
    fn usap_rules_and_exchange() {
        let args = sample().to_args();
        assert!(command_supported_by_usap(&args));
        let mut w = sample();
        w.invoke_with = Some("x".into());
        assert!(!command_supported_by_usap(&w.to_args()));
        assert!(policy_specifies_usap_pool_launch(policy::LATENCY_SENSITIVE));
        assert!(!policy_specifies_usap_pool_launch(policy::LATENCY_SENSITIVE | policy::SYSTEM_PROCESS));
        assert!(!policy_specifies_usap_pool_launch(policy::EMPTY));

        let (a, mut b) = UnixStream::pair().unwrap();
        let t = std::thread::spawn(move || {
            let mut rd = BufReader::new(b.try_clone().unwrap());
            let cmd = read_command(&mut rd).unwrap().unwrap();
            b.write_all(&777i32.to_be_bytes()).unwrap();
            cmd
        });
        let r = spawn_via_usap(a, &args).unwrap();
        assert_eq!(r, SpawnResult { pid: 777, using_wrapper: false });
        assert_eq!(t.join().unwrap(), args);
    }

    #[test]
    fn gids_for_a_plain_app_and_for_media_providers() {
        // uid 10123 of user 0: shared app gid 50123, cache gid 20123, user gid 9997
        let g = compute_gids_for_process(MountExternal::Default, 10123, &[3003], false);
        assert_eq!(g, vec![3003, 50123, 20123, 9997]);
        // user 10: cache gid 1020123, user gid 1009997
        let g = compute_gids_for_process(MountExternal::Default, 1010123, &[], false);
        assert_eq!(g, vec![50123, 1020123, 1009997]);
        let g = compute_gids_for_process(MountExternal::PassThrough, 10001, &[], true);
        assert_eq!(&g[g.len() - 5..], &[1015, 1078, 1079, 1023, 1077]);
    }

    #[test]
    fn base64_matches_java() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            assert_eq!(base64_decode(&base64_encode(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert!(base64_decode("Zm9").is_none());
        assert!(base64_decode("Zg=a").is_none());
        let data: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&data)).unwrap(), data);
    }

    #[test]
    fn preload_app_carries_an_application_info_parcel() {
        use rbbinder::{Parcel, Parcelable};
        let app = crate::ApplicationInfo::minimal("a.b", "/data/app/x/base.apk", "/data/user/0/a.b", 10001, 35);
        let mut p = Parcel::new();
        app.write_to_parcel(&mut p); // writeToParcel(parcel, 0) then marshall()
        let (client_end, server_end) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut z = FakeZygote::new("arm64-v8a");
            z.serve(server_end, |_| 1).unwrap();
            z.requests
        });
        let mut c = ZygoteClient::from_stream(client_end).unwrap();
        assert!(c.preload_app(p.data()).unwrap());
        drop(c);
        let reqs = server.join().unwrap();
        let ZygoteRequest::PreloadApp(b64) = &reqs[1] else { panic!() };
        let bytes = base64_decode(b64).unwrap();
        let mut q = Parcel::from_bytes(bytes);
        assert_eq!(crate::ApplicationInfo::read_from_parcel(&mut q).unwrap(), app);
    }
}
