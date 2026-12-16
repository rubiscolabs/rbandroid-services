//! `dexopt`: compile a dex file with `dex2oat` the way `installd`'s `dexopt()` does.
//!
//! * [`build_dex2oat_args`] is the dex2oat command line (`run_dex2oat.cpp`), a pure function of
//!   the inputs and the system properties, golden-tested.
//! * [`Installd::dexopt`] opens the output files (`.odex`/`.vdex`/`.art` as `path.tmp`, owner and
//!   mode set), the input apk, the reference profile, a swap file and the dex metadata, passes them
//!   as descriptors, forks with dropped privileges, waits (timeout 9.5 minutes), maps the exit
//!   status, and commits the files atomically (backup + rename), or rolls back.
//! * Secondary dex files (`DEXOPT_SECONDARY_DEX`) are first analysed by `dexoptanalyzer` in a child
//!   running as the app, to decide whether compilation is needed.
//! * `controlDexOptBlocking(true)` cancels running dexopts (`SIGKILL`) and makes new ones return
//!   `completed = false`.
//!
//! Files that become descriptors are real files (see [`crate::rfile`]); everything else goes
//! through [`crate::fs::Fs`].

use std::collections::HashSet;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Mutex;

use crate::exec::*;
use crate::ids::*;
use crate::layout::*;
use crate::ops::Installd;
use crate::props::Properties;
use crate::rfile::*;
use crate::types::*;
use crate::validate::*;

/// Timeout for short operations, such as merging profiles (`kShortTimeoutMs`).
pub const SHORT_TIMEOUT_MS: u64 = 60_000;
/// Timeout for long operations, such as compilation: below the PackageManager watchdog of 10
/// minutes (`kLongTimeoutMs`).
pub const LONG_TIMEOUT_MS: u64 = 570_000;

pub const ART_APEX_BIN: &str = "/apex/com.android.art/bin";

fn art_bin(name: &str) -> String {
    format!("{ART_APEX_BIN}/{name}")
}

// ---------------------------------------------------------------------------------------------
// Cancellation (`DexOptStatus`)
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct StatusInner {
    blocked: bool,
    pids: HashSet<i32>,
    killed: HashSet<i32>,
}

/// Tracks running dexopt children so they can be cancelled: `controlDexOptBlocking(true)` sets the
/// blocked flag and kills every child; `dexopt` then reports `completed = false`.
#[derive(Default)]
pub struct DexOptStatus {
    inner: Mutex<StatusInner>,
}

impl DexOptStatus {
    pub fn is_blocked(&self) -> bool {
        self.inner.lock().unwrap().blocked
    }

    /// `control_dexopt_blocking`: returns the pids to kill (when blocking).
    pub fn control_blocking(&self, block: bool) -> Vec<i32> {
        let mut g = self.inner.lock().unwrap();
        g.blocked = block;
        if !block {
            return vec![];
        }
        let pids: Vec<i32> = g.pids.drain().collect();
        for p in &pids {
            g.killed.insert(*p);
        }
        pids
    }

    /// Called right after the fork. `false`: dexopt got blocked in between, the caller must kill the child.
    fn register(&self, pid: i32) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.blocked {
            g.killed.insert(pid);
            return false;
        }
        g.pids.insert(pid);
        true
    }

    /// `check_if_killed_and_remove_dexopt_pid`: was this child killed by a cancellation?
    fn check_if_killed_and_remove(&self, pid: i32) -> bool {
        let mut g = self.inner.lock().unwrap();
        g.pids.remove(&pid);
        g.killed.remove(&pid)
    }
}

// ---------------------------------------------------------------------------------------------
// Command lines
// ---------------------------------------------------------------------------------------------

/// `ExecVHelper`: arguments in order, empty ones dropped, runtime args as `--runtime-arg X`.
#[derive(Default, Debug)]
pub struct ExecArgs {
    args: Vec<String>,
}

impl ExecArgs {
    pub fn add(&mut self, a: impl Into<String>) {
        let a = a.into();
        if !a.is_empty() {
            self.args.push(a);
        }
    }
    pub fn add_runtime(&mut self, a: impl Into<String>) {
        let a = a.into();
        if !a.is_empty() {
            self.args.push("--runtime-arg".into());
            self.args.push(a);
        }
    }
    /// `PrepareArgs(bin)`: puts the binary first.
    pub fn finish(self, bin: &str) -> Vec<String> {
        let mut v = vec![bin.to_string()];
        v.extend(self.args);
        v
    }
}

/// `MapPropertyToArg(property, format)`: `format` with `%s` replaced by the property, or "".
fn map_prop(p: &dyn Properties, prop: &str, fmt: &str) -> String {
    match p.get(prop) {
        Some(v) if !v.is_empty() => fmt.replace("%s", &v),
        _ => String::new(),
    }
}

/// `MapPropertyToArgWithBackup`.
fn map_prop_backup(p: &dyn Properties, prop: &str, backup: &str, fmt: &str) -> String {
    let a = map_prop(p, prop, fmt);
    if a.is_empty() { map_prop(p, backup, fmt) } else { a }
}

/// `select_execution_binary`: the debug build of a tool (`dex2oatd`...) when the runtime asked for
/// libartd, or for a background compile on a non-release debuggable build; only if it exists.
pub fn select_execution_binary(
    binary: &str,
    debug_binary: &str,
    background_job_compile: bool,
    is_debug_runtime: bool,
    is_release: bool,
    is_debuggable_build: bool,
    debug_exists: bool,
) -> String {
    // Do not use debug binaries for release candidates (to give more soak time).
    let is_debug_bg_job = background_job_compile && is_debuggable_build && !is_release;
    let use_debug = (is_debug_runtime || is_debug_bg_job) && debug_exists;
    if use_debug { debug_binary.to_string() } else { binary.to_string() }
}

/// What `RunDex2Oat::Initialize` takes: descriptors and paths of the files, and the knobs.
#[derive(Clone, Debug)]
pub struct Dex2oatParams {
    pub output_oat_fd: i32,
    pub output_oat_path: String,
    pub output_vdex_fd: i32,
    /// -1 when there is no app image.
    pub output_image_fd: i32,
    pub input_dex_fd: i32,
    pub input_dex_path: String,
    /// -1 when compiling from scratch (`--input-vdex-fd=-1` is still passed).
    pub input_vdex_fd: i32,
    pub dex_metadata_fd: i32,
    pub profile_fd: i32,
    pub swap_fd: i32,
    pub class_loader_context: Option<String>,
    pub class_loader_context_fds: String,
    pub instruction_set: String,
    pub compiler_filter: Option<String>,
    pub debuggable: bool,
    pub post_bootcomplete: bool,
    pub for_restore: bool,
    pub target_sdk_version: i32,
    pub enable_hidden_api_checks: bool,
    pub generate_compact_dex: bool,
    pub use_jitzygote: bool,
    pub background_job_compile: bool,
    pub compilation_reason: Option<String>,
}

/// The dex2oat command line of `RunDex2Oat::Initialize` (run_dex2oat.cpp), in its exact order:
/// boot image, input/output files, compiler config, cpu set / threads / heap / low-ram, then the
/// free-form `dalvik.vm.dex2oat-flags` (last so they can override).
pub fn build_dex2oat_args(bin: &str, p: &Dex2oatParams, props: &dyn Properties) -> Vec<String> {
    let mut a = ExecArgs::default();

    // PrepareBootImageFlags
    if p.use_jitzygote {
        // Don't pass a boot image: JIT Zygote decides which image to use.
        a.add("--force-jit-zygote");
    } else {
        a.add(map_prop(props, "dalvik.vm.boot-image", "--boot-image=%s"));
    }

    // PrepareInputFileFlags
    let basename = p.input_dex_path.rsplit('/').next().unwrap_or(&p.input_dex_path);
    a.add(format!("--zip-fd={}", p.input_dex_fd));
    a.add(format!("--zip-location={basename}"));
    a.add(format!("--oat-fd={}", p.output_oat_fd));
    a.add(format!("--oat-location={}", p.output_oat_path));
    a.add(format!("--input-vdex-fd={}", p.input_vdex_fd));
    a.add(format!("--output-vdex-fd={}", p.output_vdex_fd));
    if p.output_image_fd >= 0 {
        a.add(format!("--app-image-fd={}", p.output_image_fd));
        a.add(map_prop(props, "dalvik.vm.appimageformat", "--image-format=%s"));
    }
    if p.dex_metadata_fd > -1 {
        a.add(format!("--dm-fd={}", p.dex_metadata_fd));
    }
    if p.profile_fd != -1 {
        a.add(format!("--profile-file-fd={}", p.profile_fd));
    }
    if p.swap_fd >= 0 {
        a.add(format!("--swap-fd={}", p.swap_fd));
    }
    // The directory of the apk, as a base classpath directory.
    if let Some(i) = p.input_dex_path.rfind('/') {
        a.add(format!("--classpath-dir={}", &p.input_dex_path[..i]));
    }
    if let Some(ctx) = &p.class_loader_context {
        a.add(format!("--class-loader-context={ctx}"));
        if !p.class_loader_context_fds.is_empty() {
            a.add(format!("--class-loader-context-fds={}", p.class_loader_context_fds));
        }
    }

    // PrepareCompilerConfigFlags
    // Disable cdex if updating the input vdex in place: that combination is not supported.
    if !p.generate_compact_dex || p.input_vdex_fd == p.output_vdex_fd {
        a.add("--compact-dex-level=none");
    }
    let isa = &p.instruction_set;
    a.add(format!("--instruction-set={isa}"));
    a.add(map_prop(props, &format!("dalvik.vm.isa.{isa}.features"), "--instruction-set-features=%s"));
    a.add(map_prop(props, &format!("dalvik.vm.isa.{isa}.variant"), "--instruction-set-variant=%s"));
    match &p.compiler_filter {
        Some(f) => a.add(format!("--compiler-filter={f}")),
        None => a.add(map_prop(props, "dalvik.vm.dex2oat-filter", "--compiler-filter=%s")),
    }
    if let Some(r) = &p.compilation_reason {
        a.add(format!("--compilation-reason={r}"));
    }
    a.add(map_prop(props, "dalvik.vm.dex2oat-max-image-block-size", "--max-image-block-size=%s"));
    a.add(map_prop(props, "dalvik.vm.dex2oat-very-large", "--very-large-app-threshold=%s"));
    let mut resolve = map_prop(
        props,
        "persist.device_config.runtime.dex2oat_resolve_startup_strings",
        "--resolve-startup-const-strings=%s",
    );
    if resolve.is_empty() {
        resolve = map_prop(props, "dalvik.vm.dex2oat-resolve-startup-strings", "--resolve-startup-const-strings=%s");
    }
    a.add(resolve);
    // Debug related
    let debuggable = p.debuggable || props.get_or("dalvik.vm.always_debuggable", "") == "1";
    if debuggable {
        a.add("--debuggable");
    }
    if props.get_bool("debug.generate-debug-info", false) {
        a.add("--generate-debug-info");
    }
    if props.get_bool("dalvik.vm.dex2oat-minidebuginfo", false) {
        a.add("--generate-mini-debug-info");
    }
    // On-device signing: odsign sets this property if the AOT artifacts have the expected signatures.
    if !props.get_bool("odsign.verification.success", false) {
        a.add_runtime("-Xdeny-art-apex-data-files");
    }
    if p.target_sdk_version != 0 {
        a.add_runtime(format!("-Xtarget-sdk-version:{}", p.target_sdk_version));
    }
    if p.enable_hidden_api_checks {
        a.add_runtime("-Xhidden-api-policy:enabled");
    }

    // PrepareCompilerRuntimeAndPerfConfigFlags
    let cpu = "--cpu-set=%s";
    a.add(if p.post_bootcomplete {
        if p.for_restore {
            map_prop_backup(props, "dalvik.vm.restore-dex2oat-cpu-set", "dalvik.vm.dex2oat-cpu-set", cpu)
        } else if p.background_job_compile {
            map_prop_backup(props, "dalvik.vm.background-dex2oat-cpu-set", "dalvik.vm.dex2oat-cpu-set", cpu)
        } else {
            map_prop(props, "dalvik.vm.dex2oat-cpu-set", cpu)
        }
    } else {
        map_prop(props, "dalvik.vm.boot-dex2oat-cpu-set", cpu)
    });
    let thr = "-j%s";
    a.add(if p.post_bootcomplete {
        if p.for_restore {
            map_prop_backup(props, "dalvik.vm.restore-dex2oat-threads", "dalvik.vm.dex2oat-threads", thr)
        } else if p.background_job_compile {
            map_prop_backup(props, "dalvik.vm.background-dex2oat-threads", "dalvik.vm.dex2oat-threads", thr)
        } else {
            map_prop(props, "dalvik.vm.dex2oat-threads", thr)
        }
    } else {
        map_prop(props, "dalvik.vm.boot-dex2oat-threads", thr)
    });
    a.add_runtime(map_prop(props, "dalvik.vm.dex2oat-Xms", "-Xms%s"));
    a.add_runtime(map_prop(props, "dalvik.vm.dex2oat-Xmx", "-Xmx%s"));
    // Compile dex files in isolation on low ram devices: slower, smaller footprint.
    if props.get_bool("ro.config.low_ram", false) {
        a.add("--compile-individually");
    }

    // Free-form flags last, so they override the others (debugging).
    let extra = props.get_or("dalvik.vm.dex2oat-flags", "");
    if !extra.is_empty() {
        for f in extra.split(' ') {
            a.add(f);
        }
    }
    a.finish(bin)
}

/// `RunDexoptAnalyzer`: `dexoptanalyzer` for a secondary dex (exit code = the `DexFile` status).
#[allow(clippy::too_many_arguments)]
pub fn build_dexoptanalyzer_args(
    bin: &str,
    dex_file: &str,
    vdex_fd: i32,
    oat_fd: i32,
    zip_fd: i32,
    isa: &str,
    compiler_filter: &str,
    profile_analysis_result: i32,
    downgrade: bool,
    class_loader_context: Option<&str>,
    class_loader_context_fds: &str,
    props: &dyn Properties,
) -> Vec<String> {
    let mut a = ExecArgs::default();
    a.add(format!("--dex-file={dex_file}"));
    a.add(format!("--isa={isa}"));
    a.add(format!("--compiler-filter={compiler_filter}"));
    if oat_fd >= 0 {
        a.add(format!("--oat-fd={oat_fd}"));
    }
    if vdex_fd >= 0 {
        a.add(format!("--vdex-fd={vdex_fd}"));
    }
    a.add(format!("--zip-fd={zip_fd}"));
    a.add(format!("--profile-analysis-result={profile_analysis_result}"));
    if downgrade {
        a.add("--downgrade");
    }
    if let Some(ctx) = class_loader_context {
        a.add(format!("--class-loader-context={ctx}"));
        if !class_loader_context_fds.is_empty() {
            a.add(format!("--class-loader-context-fds={class_loader_context_fds}"));
        }
    }
    if !props.get_bool("odsign.verification.success", false) {
        a.add_runtime("-Xdeny-art-apex-data-files");
    }
    a.finish(bin)
}

/// `RunDexoptAnalyzer(class_loader_context)`: flatten a class loader context into its dex files.
pub fn build_flatten_context_args(bin: &str, ctx: &str) -> Vec<String> {
    let mut a = ExecArgs::default();
    a.add("--flatten-class-loader-context");
    a.add(format!("--class-loader-context={ctx}"));
    a.finish(bin)
}

/// `format_dexopt_error`.
pub fn format_dexopt_error(status: WaitStatus, dex_path: &str) -> String {
    if w_exited(status)
        && let Some(name) = codes::name(w_exitstatus(status))
    {
        return format!("Dex2oat invocation for {dex_path} failed: {name}");
    }
    format!("Dex2oat invocation for {dex_path} failed with 0x{status:04x}")
}

// exit codes of the secondary dex analysis child (`DexoptAnalyzerSkipCodes`)
const SEC_SKIPPED_VALIDATE_PATH: i32 = 200;
const SEC_SKIPPED_OPEN_ZIP: i32 = 201;
const SEC_SKIPPED_PREPARE_DIR: i32 = 202;
const SEC_SKIPPED_OPEN_OUTPUT: i32 = 203;
const SEC_SKIPPED_FAIL_EXEC: i32 = 204;
const SEC_SKIPPED_NO_FILE: i32 = 205;

/// `process_secondary_dexoptanalyzer_result`: dexoptanalyzer's exit code to a `dexopt_needed`.
pub fn secondary_analyzer_result(dex_path: &str, result: i32) -> Result<i32, String> {
    match result {
        0 => Ok(NO_DEXOPT_NEEDED),
        1 => Ok(DEX2OAT_FROM_SCRATCH),
        4 => Ok(-DEX2OAT_FOR_BOOT_IMAGE),
        5 => Ok(-DEX2OAT_FOR_FILTER),
        2 | 3 => Err(format!(
            "Dexoptanalyzer return the status of an oat file. Expected odex file status for secondary dex {dex_path} : dexoptanalyzer result={result}"
        )),
        SEC_SKIPPED_NO_FILE => Ok(NO_DEXOPT_NEEDED), // the file is gone: nothing to do
        SEC_SKIPPED_VALIDATE_PATH => Err("Dexoptanalyzer path validation failed".into()),
        SEC_SKIPPED_OPEN_ZIP => Err("Dexoptanalyzer open zip failed".into()),
        SEC_SKIPPED_PREPARE_DIR => Err("Dexoptanalyzer dir preparation failed".into()),
        SEC_SKIPPED_OPEN_OUTPUT => Err("Dexoptanalyzer open output failed".into()),
        SEC_SKIPPED_FAIL_EXEC => Err("Dexoptanalyzer failed to execute".into()),
        _ => Err(format!("Unexpected result from analyzing secondary dex {dex_path} result={result}")),
    }
}

// ---------------------------------------------------------------------------------------------
// dexopt()
// ---------------------------------------------------------------------------------------------

enum SecondaryResult {
    Ok { is_public: bool, dexopt_needed: i32, oat_dir: String },
    Cancelled,
    Error(String),
}

/// The in-vdex of dex2oat: a separate file, the out vdex itself (update in place), or none.
enum InVdex {
    None,
    Separate(OwnedFd),
    InPlace(i32),
}

impl InVdex {
    fn fd(&self) -> i32 {
        match self {
            InVdex::None => -1,
            InVdex::Separate(f) => f.as_raw_fd(),
            InVdex::InPlace(fd) => *fd,
        }
    }
}

fn is_file_public(path: &str) -> bool {
    std::fs::metadata(path).map(|m| std::os::unix::fs::MetadataExt::mode(&m) & 0o004 != 0).unwrap_or(false)
}

impl Installd {
    fn is_debug_runtime(&self) -> bool {
        self.props.get_or("persist.sys.dalvik.vm.lib.2", "") == "libartd.so"
    }

    /// `select_execution_binary(bin, debug_bin, background)` with the real properties and a real
    /// existence check of the debug binary.
    pub fn execution_binary(&self, name: &str, debug_name: &str, background: bool) -> String {
        let (bin, dbg) = (art_bin(name), art_bin(debug_name));
        let exists = std::fs::metadata(&dbg).is_ok();
        select_execution_binary(
            &bin,
            &dbg,
            background,
            self.is_debug_runtime(),
            self.props.get_or("ro.build.version.codename", "") == "REL",
            self.props.get_bool("ro.debuggable", false),
            exists,
        )
    }

    /// The dex2oat binary: `dex2oat64` if the device is 64-bit and `dalvik.vm.dex2oat64.enabled`.
    pub fn dex2oat_binary(&self, background: bool) -> String {
        let use64 = !self.props.get_or("ro.product.cpu.abilist64", "").is_empty()
            && self.props.get_bool("dalvik.vm.dex2oat64.enabled", false);
        if use64 {
            self.execution_binary("dex2oat64", "dex2oatd64", background)
        } else {
            self.execution_binary("dex2oat32", "dex2oatd32", background)
        }
    }

    /// `IsBootClassPathProfilingEnable`.
    pub(crate) fn boot_class_path_profiling(&self) -> bool {
        let p = self.props.get_or("dalvik.vm.profilebootclasspath", "");
        self.props.get_flag("runtime_native_boot", "profilebootclasspath", &p) == "true"
    }

    /// `ShouldUseSwapFileForDexopt` (`kDefaultProvideSwapFile = true`).
    fn should_use_swap_file(&self) -> bool {
        match self.props.get("dalvik.vm.dex2oat-swap") {
            Some(v) => v == "true",
            None => true,
        }
    }

    /// `IInstalld.dexopt`: returns `completed` (`false` = cancelled by `controlDexOptBlocking`).
    /// Errors come back as the service specific error `installd` reports: the code is the raw wait
    /// status of dex2oat (or -1), the message names the file.
    pub fn dexopt(&self, a: &DexoptArgs) -> Res<bool> {
        check_uuid(a.uuid.as_deref())?;
        check_path(&a.apk_path)?;
        check_package_name(&a.package_name)?;
        check_path_opt(a.output_path.as_deref())?;
        check_path_opt(a.dex_metadata_path.as_deref())?;
        // installd CHECK()-aborts on these; a daemon should not
        if a.dex_flags & !DEXOPT_MASK != 0 {
            return Err(illegal_argument(format!("dexopt flags contains unknown fields: {}", a.dex_flags)));
        }
        if a.dex_flags & DEXOPT_SECONDARY_DEX == 0 && a.dex_flags & (DEXOPT_STORAGE_CE | DEXOPT_STORAGE_DE) != 0 {
            return Err(illegal_argument("storage flags are only valid for secondary dex files"));
        }
        let uid = a.uid as u32;
        let user = multiuser_get_user_id(uid);
        self.with_pkg_user(&a.package_name, user, || {
            let mut oat_dir = a.output_path.clone();
            if let Some(d) = &oat_dir
                && self.create_oat_dirs_locked(&a.package_name, d, std::slice::from_ref(&a.instruction_set)).is_err()
            {
                // Can't create the oat dir: let dexopt use the dalvik cache.
                oat_dir = None;
            }
            let mut error_msg = String::new();
            let mut completed = false;
            let res = self.dexopt_impl(a, oat_dir.as_deref(), &mut error_msg, &mut completed);
            if res != 0 {
                return Err(error_code(res, error_msg));
            }
            Ok(completed)
        })
    }

    /// `dexopt()` of dexopt.cpp: 0 on success (see `completed`), else the error code.
    fn dexopt_impl(&self, a: &DexoptArgs, oat_dir: Option<&str>, error_msg: &mut String, completed: &mut bool) -> i32 {
        *completed = true;
        if self.dexopt_status.is_blocked() {
            *completed = false;
            return 0;
        }
        let dex_path = a.apk_path.as_str();
        if dex_path.len() >= PKG_PATH_MAX - 8 {
            *error_msg = format!("Failed to validate {dex_path}");
            return -1;
        }
        if a.class_loader_context.as_ref().is_some_and(|c| c.len() > PKG_PATH_MAX) {
            *error_msg = format!("Class loader context exceeds the allowed size: {}", a.class_loader_context.as_deref().unwrap_or(""));
            return -1;
        }
        let flags = a.dex_flags;
        let uid = a.uid as u32;
        let mut is_public = flags & DEXOPT_PUBLIC != 0;
        let debuggable = flags & DEXOPT_DEBUGGABLE != 0;
        let boot_complete = flags & DEXOPT_BOOTCOMPLETE != 0;
        let profile_guided = flags & DEXOPT_PROFILE_GUIDED != 0;
        let is_secondary = flags & DEXOPT_SECONDARY_DEX != 0;
        let background = flags & DEXOPT_IDLE_BACKGROUND_JOB != 0;
        let hidden_api = flags & DEXOPT_ENABLE_HIDDEN_API_CHECKS != 0;
        let compact_dex = flags & DEXOPT_GENERATE_COMPACT_DEX != 0;
        let mut generate_app_image = flags & DEXOPT_GENERATE_APP_IMAGE != 0;
        let for_restore = flags & DEXOPT_FOR_RESTORE != 0;
        let isa = a.instruction_set.as_str();
        let mut dexopt_needed = a.dexopt_needed;
        let mut oat_dir_owned = oat_dir.map(str::to_string);

        // Secondary dex: decide whether it needs compiling (dexoptanalyzer, as the app).
        let mut context_dex_paths: Vec<String> = Vec::new();
        if is_secondary {
            match self.get_class_loader_context_dex_paths(a.class_loader_context.as_deref(), uid) {
                Some(p) => context_dex_paths = p,
                None => {
                    *error_msg = "Failed acquiring context dex paths".into();
                    return -1;
                }
            }
            match self.process_secondary_dex_dexopt(a, &context_dex_paths) {
                SecondaryResult::Ok { is_public: p, dexopt_needed: n, oat_dir: d } => {
                    is_public = p;
                    dexopt_needed = n;
                    oat_dir_owned = Some(d);
                    if dexopt_needed == NO_DEXOPT_NEEDED {
                        *completed = true;
                        return 0; // nothing to do
                    }
                }
                SecondaryResult::Cancelled => {
                    *completed = false;
                    return 0;
                }
                SecondaryResult::Error(m) => {
                    *error_msg = if m.is_empty() { "Failed processing secondary.".into() } else { m };
                    return -1;
                }
            }
        }
        let oat_dir = oat_dir_owned.as_deref();

        // Open the input file.
        let in_dex = match open_raw(dex_path, libc::O_RDONLY, 0) {
            Ok(f) => f,
            Err(_) => {
                *error_msg = format!("installd cannot open '{dex_path}' for input during dexopt");
                return -1;
            }
        };
        // Open the class loader context dex files.
        let mut context_fds: Vec<OwnedFd> = Vec::new();
        for p in &context_dex_paths {
            match open_raw(p, libc::O_RDONLY, 0) {
                Ok(f) => context_fds.push(f),
                Err(_) => {
                    *error_msg = format!("installd cannot open '{p}' for input during dexopt");
                    return -1;
                }
            }
        }
        // The dalvik cache's per-isa dir (created by nobody else on a device without init's art
        // setup): deliberate addition, so that dexopt without an oat dir works out of the box.
        if oat_dir.is_none_or(|d| d.starts_with('!')) && !isa.contains('/') && !isa.is_empty() {
            let _ = crate::fsutil::fs_prepare_dir(&*self.fs, &format!("{}/{isa}", self.layout.dalvik_cache()), 0o771, 0, 0);
        }
        // Create the output OAT file.
        let Some(out_oat_path) = self.layout.oat_out_path(dex_path, isa, oat_dir, is_secondary) else {
            *error_msg = "Could not open out oat file.".into();
            return -1;
        };
        let mut out_oat = RestorableFile::create_writable(&out_oat_path, 0o644);
        if !out_oat.is_open() || !set_permissions_and_ownership(out_oat.fd(), is_public, uid, is_secondary) {
            *error_msg = "Could not open out oat file.".into();
            return -1;
        }
        // Open the vdex files.
        let mut in_vdex = InVdex::None;
        let mut out_vdex = RestorableFile::none();
        if !self.open_vdex_files(
            dex_path,
            out_oat.path(),
            dexopt_needed,
            isa,
            is_public,
            uid,
            is_secondary,
            profile_guided,
            &mut in_vdex,
            &mut out_vdex,
        ) {
            *error_msg = "Could not open vdex files.".into();
            return -1;
        }
        // Swap file (unlinked at once: it should not hit flash).
        let swap_fd = self.maybe_open_swap_file(out_oat.path());
        // The reference profile (cleared again if this fails).
        let mut reference_profile =
            self.maybe_open_reference_profile(&a.package_name, dex_path, a.profile_name.as_deref(), profile_guided, is_public, uid, is_secondary);
        // No app image with an empty or missing reference profile: no speedup, only overhead.
        if reference_profile.fd() == -1 || file_size(reference_profile.fd()) == Some(0) {
            generate_app_image = false;
        }
        let mut out_image = self.maybe_open_app_image(out_oat.path(), generate_app_image, is_public, uid, is_secondary);
        let dex_metadata = a.dex_metadata_path.as_deref().and_then(|p| open_raw(p, libc::O_RDONLY | libc::O_NOFOLLOW, 0).ok());

        let jitzygote = self.props.get_flag("runtime_native_boot", "enable_apex_image", "") == "true"
            || self.boot_class_path_profiling();
        let bin = self.dex2oat_binary(background);
        let params = Dex2oatParams {
            output_oat_fd: out_oat.fd(),
            output_oat_path: out_oat.path().to_string(),
            output_vdex_fd: out_vdex.fd(),
            output_image_fd: out_image.fd(),
            input_dex_fd: in_dex.as_raw_fd(),
            input_dex_path: dex_path.to_string(),
            input_vdex_fd: in_vdex.fd(),
            dex_metadata_fd: dex_metadata.as_ref().map_or(-1, |f| f.as_raw_fd()),
            profile_fd: reference_profile.fd(),
            swap_fd: swap_fd.as_ref().map_or(-1, |f| f.as_raw_fd()),
            class_loader_context: a.class_loader_context.clone(),
            class_loader_context_fds: join_fds(&context_fds),
            instruction_set: isa.to_string(),
            compiler_filter: Some(a.compiler_filter.clone()),
            debuggable,
            post_bootcomplete: boot_complete,
            for_restore,
            target_sdk_version: a.target_sdk_version,
            enable_hidden_api_checks: hidden_api,
            generate_compact_dex: compact_dex,
            use_jitzygote: jitzygote,
            background_job_compile: background,
            compilation_reason: a.compilation_reason.clone(),
        };
        let argv = build_dex2oat_args(&bin, &params, &*self.props);
        let mut keep: Vec<i32> = vec![params.input_dex_fd, params.output_oat_fd, params.output_vdex_fd];
        for fd in [params.input_vdex_fd, params.output_image_fd, params.dex_metadata_fd, params.profile_fd, params.swap_fd] {
            if fd >= 0 {
                keep.push(fd);
            }
        }
        keep.extend(context_fds.iter().map(|f| f.as_raw_fd()));
        let job = Job { argv, keep_fds: keep, flock_fd: Some(out_oat.fd()), exec_fail_code: codes::DEX2OAT_EXEC };
        if std::env::var_os("RB_INSTALLD_TRACE").is_some() {
            eprintln!("rbinstalld: dexopt {dex_path}: {}", job.argv.join(" "));
        }

        if self.dexopt_status.is_blocked() {
            *completed = false;
            reference_profile.disable_cleanup();
            return 0;
        }
        let pid = std::cell::Cell::new(0);
        let mut on_spawn = |p: i32| {
            pid.set(p);
            if !self.dexopt_status.register(p) {
                self.dex_runner.kill(p);
            }
        };
        let r = self.dex_runner.run(ForkRequest {
            uid: Some(uid),
            background: boot_complete, // SetDex2OatScheduling(set_to_bg = boot_complete)
            timeout_ms: LONG_TIMEOUT_MS,
            capture_stdout: false,
            rlimit_cpu_secs: None,
            work: ChildWork::Exec(&job),
            on_spawn: &mut on_spawn,
        });
        let cancelled = self.dexopt_status.check_if_killed_and_remove(pid.get());
        if let Some(e) = r.spawn_error {
            *error_msg = format!("Dex2oat invocation for {dex_path} failed: fork: {e}");
            return -1;
        }
        let res = r.status;
        if res != 0 {
            if !w_exited(res) && w_termsig(res) == libc::SIGKILL && cancelled {
                // cancelled, not an error
                *completed = false;
                reference_profile.disable_cleanup();
                return 0;
            }
            *error_msg = format_dexopt_error(res, dex_path);
            return res;
        }

        // dex2oat ran successfully, so the profile is safe to keep.
        reference_profile.disable_cleanup();

        // Commit the work files; if committing fails try to restore the backups, else remove all.
        let all = |o: &mut RestorableFile, v: &mut RestorableFile, i: &mut RestorableFile| {
            o.reset_and_remove_all();
            v.reset_and_remove_all();
            i.reset_and_remove_all();
        };
        if !out_oat.create_backup() || !out_vdex.create_backup() || !out_image.create_backup() {
            all(&mut out_oat, &mut out_vdex, &mut out_image);
            return -1;
        }
        if !out_oat.commit() || !out_vdex.commit() || !out_image.commit() {
            if !out_oat.restore_backup() || !out_vdex.restore_backup() || !out_image.restore_backup() {
                all(&mut out_oat, &mut out_vdex, &mut out_image);
            }
            return -1;
        }
        out_oat.remove_backup();
        out_vdex.remove_backup();
        out_image.remove_backup();
        *completed = true;
        0
    }

    /// `open_vdex_files_for_dex2oat`: the output vdex (work file) and, unless compiling from scratch,
    /// the existing vdex to read (the same file when updating in place).
    #[allow(clippy::too_many_arguments)]
    fn open_vdex_files(
        &self,
        apk_path: &str,
        out_oat_path: &str,
        dexopt_needed: i32,
        isa: &str,
        is_public: bool,
        uid: u32,
        is_secondary: bool,
        profile_guided: bool,
        in_vdex: &mut InVdex,
        out_vdex: &mut RestorableFile,
    ) -> bool {
        let action = dexopt_needed.abs();
        let is_odex_location = dexopt_needed < 0;
        let Some(out_vdex_path) = vdex_path_for_oat(out_oat_path) else { return false };
        // Create the work file first. All files will be deleted when it fails.
        *out_vdex = RestorableFile::create_writable(&out_vdex_path, 0o644);
        if !out_vdex.is_open() {
            return false;
        }
        let mut in_place = false;
        if action != DEX2OAT_FROM_SCRATCH {
            // Open the possibly existing vdex; if none exists dex2oat gets -1.
            let path = if is_odex_location {
                match self.layout.calculate_odex_file_path(apk_path, isa) {
                    Some(p) => p,
                    None => return false,
                }
            } else {
                out_oat_path.to_string()
            };
            let Some(in_vdex_path) = vdex_path_for_oat(&path) else { return false };
            // Update in place iff reading and writing the same vdex, because of a boot image change
            // (so no running process uses it), and not profile guided (dexlayout needs two files).
            in_place = in_vdex_path == out_vdex_path && action == DEX2OAT_FOR_BOOT_IMAGE && !profile_guided;
            if in_place {
                let _ = std::fs::remove_file(&in_vdex_path); // dex2oat invalidates it anyway
                *in_vdex = InVdex::InPlace(out_vdex.fd());
            } else if let Ok(f) = open_raw(&in_vdex_path, libc::O_RDONLY, 0) {
                *in_vdex = InVdex::Separate(f);
            }
        }
        let _ = in_place;
        set_permissions_and_ownership(out_vdex.fd(), is_public, uid, is_secondary)
    }

    /// `maybe_open_dexopt_swap_file`.
    fn maybe_open_swap_file(&self, out_oat_path: &str) -> Option<OwnedFd> {
        if !self.should_use_swap_file() {
            return None;
        }
        let swap = format!("{out_oat_path}.swap");
        let _ = std::fs::remove_file(&swap);
        let fd = open_raw(&swap, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600).ok();
        if fd.is_some() {
            let _ = std::fs::remove_file(&swap); // we don't want it to hit flash
        }
        fd
    }

    /// `maybe_open_reference_profile`: the reference profile (read only: dex2oat does not get write
    /// access), unless not profile guided, compiling the system server (`*` package) or a public
    /// secondary dex (that would expose how its owner uses it).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn maybe_open_reference_profile(
        &self,
        pkg: &str,
        dex_path: &str,
        profile_name: Option<&str>,
        profile_guided: bool,
        is_public: bool,
        uid: u32,
        is_secondary: bool,
    ) -> OpenFile {
        if !profile_guided || pkg.starts_with('*') {
            return OpenFile::none();
        }
        if is_secondary && is_public {
            return OpenFile::none();
        }
        let location = if is_secondary {
            dex_path.to_string()
        } else {
            match profile_name {
                Some(n) => n.to_string(),
                None => return OpenFile::none(), // system server recompilation from ZygoteInit
            }
        };
        let Some(path) = self.layout.reference_profile_path(pkg, &location, is_secondary) else {
            return OpenFile::none();
        };
        let fd = open_profile(uid, &path, libc::O_RDONLY, 0o640);
        OpenFile::profile(fd, &path)
    }

    /// `maybe_open_app_image`: the `.art` work file (when asked for, and the format property is
    /// set), else any stale one is removed.
    fn maybe_open_app_image(&self, out_oat_path: &str, generate: bool, is_public: bool, uid: u32, secondary: bool) -> RestorableFile {
        let Some(image_path) = image_path_for_oat(out_oat_path) else { return RestorableFile::none() };
        if !generate || self.props.get_or("dalvik.vm.appimageformat", "").is_empty() {
            RestorableFile::remove_all(&image_path);
            return RestorableFile::none();
        }
        let mut f = RestorableFile::create_writable(&image_path, 0o600);
        if !f.is_open() || !set_permissions_and_ownership(f.fd(), is_public, uid, secondary) {
            f.reset();
            return RestorableFile::none();
        }
        f
    }

    /// `get_class_loader_context_dex_paths`: the dex files of a class loader context
    /// (`dexoptanalyzer --flatten-class-loader-context`, as the app). `None` = failure.
    fn get_class_loader_context_dex_paths(&self, ctx: Option<&str>, uid: u32) -> Option<Vec<String>> {
        let Some(ctx) = ctx else { return Some(vec![]) };
        let bin = self.execution_binary("dexoptanalyzer", "dexoptanalyzerd", true);
        let job = Job { argv: build_flatten_context_args(&bin, ctx), exec_fail_code: SEC_SKIPPED_FAIL_EXEC, ..Default::default() };
        let r = self.dex_runner.run(ForkRequest {
            uid: Some(uid),
            background: false,
            timeout_ms: SHORT_TIMEOUT_MS,
            capture_stdout: true,
            rlimit_cpu_secs: None,
            work: ChildWork::Exec(&job),
            on_spawn: &mut |_| {},
        });
        const FLATTEN_SUCCESS: i32 = 50;
        if r.spawn_error.is_some() || !w_exited(r.status) || w_exitstatus(r.status) != FLATTEN_SUCCESS {
            return None;
        }
        let s = String::from_utf8_lossy(&r.stdout).into_owned();
        Some(if s.is_empty() { vec![] } else { s.split(':').map(str::to_string).collect() })
    }

    /// `process_secondary_dex_dexopt`: run dexoptanalyzer for a secondary dex in a child that is
    /// the app (validates the path, opens the files, prepares `oat/<isa>`, analyses the profiles),
    /// then decide `dexopt_needed`.
    fn process_secondary_dex_dexopt(&self, a: &DexoptArgs, context_dex_paths: &[String]) -> SecondaryResult {
        let dex_path = a.apk_path.as_str();
        let flags = a.dex_flags;
        let uid = a.uid as u32;
        let isa = a.instruction_set.as_str();
        if self.dexopt_status.is_blocked() {
            return SecondaryResult::Cancelled;
        }
        let ce = match (flags & DEXOPT_STORAGE_CE != 0, flags & DEXOPT_STORAGE_DE != 0) {
            (true, true) => return SecondaryResult::Error("Ambiguous secondary dex storage flag. Both, CE and DE, flags are set".into()),
            (true, false) => true,
            (false, true) => false,
            (false, false) => return SecondaryResult::Error("Secondary dex storage flag must be set".into()),
        };
        let Some((oat_dir, _oat_isa_dir, _oat_path)) = self.layout.secondary_dex_oat_layout(dex_path, isa) else {
            return SecondaryResult::Error("Could not create secondary odex layout: Unexpected dir structure".into());
        };
        let uuid = a.uuid.clone();
        let bin = self.execution_binary("dexoptanalyzer", "dexoptanalyzerd", true);
        let mut held: Vec<OwnedFd> = Vec::new();
        let pid = std::cell::Cell::new(0);
        let mut body = |_ctx: &mut ChildCtx| -> ChildAction {
            // Validate the path structure.
            let legacy = self.legacy_data_data();
            if !self.layout.validate_secondary_dex_path(&a.package_name, dex_path, uuid.as_deref(), uid, ce, legacy) {
                return ChildAction::Exit(SEC_SKIPPED_VALIDATE_PATH);
            }
            // Open the dex file.
            let zip = match open_raw(dex_path, libc::O_RDONLY, 0) {
                Ok(f) => f,
                Err(e) => {
                    return ChildAction::Exit(if e.raw_os_error() == Some(libc::ENOENT) { SEC_SKIPPED_NO_FILE } else { SEC_SKIPPED_OPEN_ZIP });
                }
            };
            // Open the class loader context dex files.
            let mut ctx_fds = Vec::new();
            for p in context_dex_paths {
                match open_raw(p, libc::O_RDONLY, 0) {
                    Ok(f) => ctx_fds.push(f),
                    Err(e) => {
                        return ChildAction::Exit(if e.raw_os_error() == Some(libc::ENOENT) { SEC_SKIPPED_NO_FILE } else { SEC_SKIPPED_OPEN_ZIP });
                    }
                }
            }
            // Prepare the oat directories.
            if !self.prepare_secondary_dex_oat_dir(dex_path, uid, isa) {
                return ChildAction::Exit(SEC_SKIPPED_PREPARE_DIR);
            }
            // Open the vdex/oat files if any.
            let Some(oat_path) = self.layout.oat_out_path(dex_path, isa, Some(&oat_dir), true) else {
                return ChildAction::Exit(SEC_SKIPPED_OPEN_OUTPUT);
            };
            let oat_fd = open_raw(&oat_path, libc::O_RDONLY, 0).ok();
            let vdex_fd = vdex_path_for_oat(&oat_path).and_then(|p| open_raw(&p, libc::O_RDONLY, 0).ok());
            // Analyze profiles.
            let analysis = self.analyze_profiles(uid, &a.package_name, dex_path, true);
            let (zip_n, oat_n, vdex_n) =
                (zip.as_raw_fd(), oat_fd.as_ref().map_or(-1, |f| f.as_raw_fd()), vdex_fd.as_ref().map_or(-1, |f| f.as_raw_fd()));
            let ctx_fd_s = join_fds(&ctx_fds);
            let argv = build_dexoptanalyzer_args(
                &bin,
                dex_path,
                vdex_n,
                oat_n,
                zip_n,
                isa,
                &a.compiler_filter,
                analysis,
                a.downgrade,
                a.class_loader_context.as_deref(),
                &ctx_fd_s,
                &*self.props,
            );
            let mut keep = vec![zip_n];
            keep.extend([oat_n, vdex_n].into_iter().filter(|f| *f >= 0));
            keep.extend(ctx_fds.iter().map(|f| f.as_raw_fd()));
            // keep the descriptors alive until the exec (or until the caller drops them)
            held.push(zip);
            held.extend(oat_fd);
            held.extend(vdex_fd);
            held.extend(ctx_fds);
            ChildAction::Exec(Job { argv, keep_fds: keep, flock_fd: None, exec_fail_code: SEC_SKIPPED_FAIL_EXEC })
        };
        let mut on_spawn = |p: i32| {
            pid.set(p);
            if !self.dexopt_status.register(p) {
                self.dex_runner.kill(p);
            }
        };
        let r = self.dex_runner.run(ForkRequest {
            uid: Some(uid),
            background: false,
            timeout_ms: SHORT_TIMEOUT_MS,
            capture_stdout: false,
            rlimit_cpu_secs: None,
            work: ChildWork::Closure(&mut body),
            on_spawn: &mut on_spawn,
        });
        let cancelled = self.dexopt_status.check_if_killed_and_remove(pid.get());
        if !w_exited(r.status) {
            if w_termsig(r.status) == libc::SIGKILL && cancelled {
                return SecondaryResult::Cancelled;
            }
            return SecondaryResult::Error(format!("dexoptanalyzer failed for path {dex_path}: 0x{:04x}", r.status));
        }
        let code = w_exitstatus(r.status);
        let mut needed = match secondary_analyzer_result(dex_path, code) {
            Ok(n) => n,
            Err(m) => return SecondaryResult::Error(m),
        };
        // Run dexopt only if needed or forced (the analyzer runs even then: it simplifies the code).
        if code != SEC_SKIPPED_NO_FILE && flags & DEXOPT_FORCE != 0 {
            needed = DEX2OAT_FROM_SCRATCH;
        }
        // Make the oat file public only if the dex file is.
        let is_public = flags & DEXOPT_PUBLIC != 0 && is_file_public(dex_path);
        SecondaryResult::Ok { is_public, dexopt_needed: needed, oat_dir }
    }

    /// `prepare_secondary_dex_oat_dir`: `<dex dir>/oat` and `.../oat/<isa>` (`rwxrwx--x`, the app).
    fn prepare_secondary_dex_oat_dir(&self, dex_path: &str, uid: u32, isa: &str) -> bool {
        let Some(i) = dex_path.rfind('/') else { return false };
        let dex_dir = &dex_path[..i];
        let mode = 0o771;
        if crate::fsutil::prepare_app_cache_dir(&*self.fs, dex_dir, "oat", mode, uid, uid) != 0 {
            return false;
        }
        crate::fsutil::prepare_app_cache_dir(&*self.fs, &format!("{dex_dir}/oat"), isa, mode, uid, uid) == 0
    }

    // -- odex management ----------------------------------------------------------------------

    /// `rmdex`: remove the dalvik-cache artifact of a code path (an old format odex).
    pub fn rmdex(&self, code_path: &str, instruction_set: &str) -> Res<()> {
        check_path(code_path)?;
        if !self.layout.validate_apk_path(code_path) && !self.layout.validate_system_app_path(code_path) {
            return Err(error_code(libc::EINVAL, format!("Invalid path {code_path}")));
        }
        let Some(dex_path) = self.layout.create_cache_path(code_path, instruction_set) else {
            return Err(error_code(libc::EINVAL, format!("Failed to create cache path for {code_path}")));
        };
        match self.fs.unlink(&dex_path) {
            Ok(()) => Ok(()),
            // It's ok if we don't have a dalvik cache path: report only when it exists but could not be unlinked.
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
            Err(e) => Err(error_io(&e, format!("Failed to unlink {dex_path}"))),
        }
    }

    /// `create_oat_out_path` for the primary-apk odex calls.
    fn primary_oat_path(&self, apk_path: &str, isa: &str, output_path: Option<&str>) -> Option<String> {
        self.layout.oat_out_path(apk_path, isa, output_path, false)
    }

    /// `deleteOdex`: delete the odex, vdex and app image of an apk; returns the bytes freed.
    pub fn delete_odex(&self, pkg: &str, apk_path: &str, isa: &str, output_path: Option<&str>) -> Res<i64> {
        check_package_name(pkg)?;
        check_path(apk_path)?;
        check_path_opt(output_path)?;
        self.with_pkg(pkg, || {
            let Some(out) = self.primary_oat_path(apk_path, isa, output_path) else {
                return Err(error_code(libc::EINVAL, format!("Cannot create apk path for {apk_path}")));
            };
            let unlink_and_check = |p: Option<String>| -> Result<i64, std::io::Error> {
                let Some(p) = p else { return Ok(0) };
                match self.fs.stat(&p) {
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(0),
                    Err(e) => return Err(e),
                    Ok(st) => match self.fs.unlink(&p) {
                        Ok(()) => Ok(st.size as i64),
                        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(st.size as i64),
                        Err(e) => Err(e),
                    },
                }
            };
            let oat = unlink_and_check(Some(out.clone()));
            let art = unlink_and_check(image_path_for_oat(&out));
            let vdex = unlink_and_check(vdex_path_for_oat(&out));
            match (oat, art, vdex) {
                (Ok(a), Ok(b), Ok(c)) => Ok(a + b + c),
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => Err(error_io(&e, "Failed to delete odex")),
            }
        })
    }

    /// `getOdexVisibility`: `ODEX_NOT_FOUND`, `ODEX_IS_PUBLIC` (world readable) or `ODEX_IS_PRIVATE`.
    pub fn get_odex_visibility(&self, pkg: &str, apk_path: &str, isa: &str, output_path: Option<&str>) -> Res<i32> {
        check_package_name(pkg)?;
        check_path(apk_path)?;
        check_path_opt(output_path)?;
        self.with_pkg(pkg, || {
            let Some(oat) = self.primary_oat_path(apk_path, isa, output_path) else {
                return Err(error_code(libc::EINVAL, "Cannot create oat path"));
            };
            match self.fs.stat(&oat) {
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(ODEX_NOT_FOUND),
                Err(e) => Err(error_io(&e, format!("Could not stat {oat}"))),
                Ok(st) => Ok(if st.mode & 0o004 != 0 { ODEX_IS_PUBLIC } else { ODEX_IS_PRIVATE }),
            }
        })
    }

    /// `controlDexOptBlocking`: block (and cancel the running) or unblock dexopt.
    pub fn control_dexopt_blocking(&self, block: bool) {
        for pid in self.dexopt_status.control_blocking(block) {
            self.dex_runner.kill(pid);
        }
    }

    pub fn is_dexopt_blocked(&self) -> bool {
        self.dexopt_status.is_blocked()
    }
}

/// `set_permissions_and_ownership`: mode `0640` (`0644` if public); primary artifacts belong to
/// `system`, secondary ones to the app; the group is the app.
pub fn set_permissions_and_ownership(fd: i32, is_public: bool, uid: u32, is_secondary: bool) -> bool {
    let owning_uid = if is_secondary { uid } else { AID_SYSTEM };
    fchmod(fd, 0o640 | if is_public { 0o004 } else { 0 }).is_ok() && fchown(fd, owning_uid, uid).is_ok()
}

fn join_fds(fds: &[OwnedFd]) -> String {
    fds.iter().map(|f| f.as_raw_fd().to_string()).collect::<Vec<_>>().join(":")
}
