//! ART profiles: `mergeProfiles`, `dumpProfiles`, `copySystemProfile`, `prepareAppProfile`,
//! `createProfileSnapshot`, `clearAppProfiles`, `destroyAppProfiles`, `deleteReferenceProfile`,
//! `destroyProfileSnapshot` (the `profman` parts of `dexopt.cpp`).
//!
//! `profman` is run as the app (or its shared gid) with the profile files passed as descriptors
//! (`--reference-profile-file-fd`, `--profile-file-fd`, `--apk-fd`). Profile files are real files
//! (descriptors), see [`crate::rfile`].

use std::os::fd::{AsRawFd, OwnedFd};

use crate::dexopt::*;
use crate::exec::*;
use crate::fsutil::*;
use crate::ids::*;
use crate::ops::Installd;
use crate::props::Properties;
use crate::rfile::*;
use crate::types::*;
use crate::validate::*;
use crate::zipscan::zip_has_entry;

// profman exit codes (profman.cc / dexopt.cpp)
const PROFMAN_SUCCESS: i32 = 0;
const PROFMAN_COMPILE: i32 = 1;
const PROFMAN_SKIP_NOT_ENOUGH_DELTA: i32 = 2;
const PROFMAN_BAD_PROFILES: i32 = 3;
const PROFMAN_ERROR_IO: i32 = 4;
const PROFMAN_ERROR_LOCKING: i32 = 5;
const PROFMAN_ERROR_DIFFERENT_VERSIONS: i32 = 6;
const PROFMAN_SKIP_EMPTY_PROFILES: i32 = 7;

/// What `RunProfman::SetupArgs` takes.
#[derive(Clone, Debug, Default)]
pub struct ProfmanParams {
    /// -1 for none.
    pub reference_profile_fd: i32,
    pub profile_fds: Vec<i32>,
    pub apk_fds: Vec<i32>,
    pub dex_locations: Vec<String>,
    pub copy_and_update: bool,
    pub for_snapshot: bool,
    pub for_boot_image: bool,
    /// `Some(output fd)`: dump mode; the flag says classes-and-methods (else `--dump-only`).
    pub dump: Option<(bool, i32)>,
}

/// The profman command line (dexopt.cpp `RunProfman`).
pub fn build_profman_args(bin: &str, p: &ProfmanParams, props: &dyn Properties) -> Vec<String> {
    let mut a = ExecArgs::default();
    if let Some((classes_and_methods, out_fd)) = p.dump {
        a.add(if classes_and_methods { "--dump-classes-and-methods" } else { "--dump-only" });
        a.add(format!("--dump-output-to-fd={out_fd}"));
    }
    if p.reference_profile_fd != -1 {
        a.add(format!("--reference-profile-file-fd={}", p.reference_profile_fd));
    }
    for fd in &p.profile_fds {
        a.add(format!("--profile-file-fd={fd}"));
    }
    for fd in &p.apk_fds {
        a.add(format!("--apk-fd={fd}"));
    }
    for l in &p.dex_locations {
        a.add(format!("--dex-location={l}"));
    }
    if p.copy_and_update {
        a.add("--copy-and-update-profile-key");
    }
    if p.for_snapshot {
        a.add("--force-merge");
    }
    if p.for_boot_image {
        a.add("--boot-image-merge");
    }
    // The percent won't exceed 100, otherwise don't set it and use profman's default.
    let classes = props.get_u32("dalvik.vm.bgdexopt.new-classes-percent", u32::MAX);
    if classes <= 100 {
        a.add(format!("--min-new-classes-percent-change={classes}"));
    }
    let methods = props.get_u32("dalvik.vm.bgdexopt.new-methods-percent", u32::MAX);
    if methods <= 100 {
        a.add(format!("--min-new-methods-percent-change={methods}"));
    }
    a.finish(bin)
}

/// `cleanup_output_fd`: a subprocess that crashed while writing a system managed file may have
/// corrupted it (or deadlocked on its flock): remove it. The process that holds the descriptor keeps access.
fn cleanup_output_fd(fd: i32) -> bool {
    match std::fs::read_link(format!("/proc/self/fd/{fd}")) {
        Ok(p) => match std::fs::remove_file(&p) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        },
        Err(_) => false,
    }
}

impl Installd {
    fn profman_binary(&self) -> String {
        self.execution_binary("profman", "profmand", true)
    }

    /// Runs profman as `uid` with the given descriptors kept open; returns the wait status
    /// (`exited(255)` if it could not even be forked).
    fn run_profman(&self, argv: Vec<String>, uid: u32, keep_fds: Vec<i32>) -> WaitStatus {
        let job = Job { argv, keep_fds, flock_fd: None, exec_fail_code: codes::PROFMAN_EXEC };
        let r = self.profman_runner.run(ForkRequest {
            uid: Some(uid),
            background: false,
            timeout_ms: SHORT_TIMEOUT_MS,
            capture_stdout: false,
            rlimit_cpu_secs: None,
            work: ChildWork::Exec(&job),
            on_spawn: &mut |_| {},
        });
        if r.spawn_error.is_some() { exited(255) } else { r.status }
    }

    // -- opening ---------------------------------------------------------------------------------

    /// `open_reference_profile`: read-write opens (created `0640`, owned by the app) are refused
    /// when ART Service is active (it assumes profiles are immutable).
    fn open_reference_profile(&self, uid: u32, pkg: &str, location: &str, read_write: bool, secondary: bool) -> Option<OwnedFd> {
        let path = self.layout.reference_profile_path(pkg, location, secondary)?;
        if read_write && self.props.get_bool("dalvik.vm.useartservice", false) {
            return None;
        }
        open_profile(
            uid,
            &path,
            if read_write { libc::O_CREAT | libc::O_RDWR } else { libc::O_RDONLY },
            0o640, // S_IRUSR | S_IWUSR | S_IRGRP, so that ART can also read it when apps run
        )
    }

    fn open_current_profile(&self, uid: u32, user: u32, pkg: &str, location: &str, secondary: bool) -> Option<OwnedFd> {
        let path = self.layout.current_profile_path(user, pkg, location, secondary)?;
        open_profile(uid, &path, libc::O_RDONLY, 0)
    }

    /// `open_profile_files`: the reference profile (read-write: profman saves the merge into it) and
    /// the current profiles of the users (only the owner's for a secondary dex).
    fn open_profile_files(&self, uid: u32, pkg: &str, location: &str, secondary: bool) -> (Vec<OwnedFd>, Option<OwnedFd>) {
        let reference = self.open_reference_profile(uid, pkg, location, true, secondary);
        let users =
            if secondary { vec![multiuser_get_user_id(uid)] } else { get_known_users(&*self.fs, &self.layout, None) };
        let mut cur = Vec::new();
        for u in users {
            if let Some(fd) = self.open_current_profile(uid, u, pkg, location, secondary) {
                cur.push(fd);
            }
        }
        (cur, reference)
    }

    // -- clearing ----------------------------------------------------------------------------------

    pub(crate) fn clear_reference_profile(&self, pkg: &str, location: &str, secondary: bool) -> bool {
        match self.layout.reference_profile_path(pkg, location, secondary) {
            Some(p) => clear_profile(&p),
            None => false,
        }
    }
    pub(crate) fn clear_current_profile(&self, pkg: &str, location: &str, user: u32, secondary: bool) -> bool {
        match self.layout.current_profile_path(user, pkg, location, secondary) {
            Some(p) => clear_profile(&p),
            None => false,
        }
    }
    /// `clear_primary_current_profiles`: the profile of every known user.
    pub(crate) fn clear_primary_current_profiles(&self, pkg: &str, location: &str) -> bool {
        let mut ok = true;
        for u in get_known_users(&*self.fs, &self.layout, None) {
            ok &= self.clear_current_profile(pkg, location, u, false);
        }
        ok
    }

    // -- analysis ----------------------------------------------------------------------------------

    /// `analyze_profiles`: merge the current profiles into the reference profile with profman and
    /// decide (by its exit code) whether recompiling is worthwhile. Returns a `PROFILES_ANALYSIS_*`.
    pub(crate) fn analyze_profiles(&self, uid: u32, pkg: &str, location: &str, secondary: bool) -> i32 {
        let (profiles, reference) = self.open_profile_files(uid, pkg, location, secondary);
        let Some(reference) = reference else { return PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES };
        if profiles.is_empty() {
            return PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES;
        }
        let params = ProfmanParams {
            reference_profile_fd: reference.as_raw_fd(),
            profile_fds: profiles.iter().map(|f| f.as_raw_fd()).collect(),
            for_boot_image: self.boot_class_path_profiling(),
            ..Default::default()
        };
        let argv = build_profman_args(&self.profman_binary(), &params, &*self.props);
        let mut keep = params.profile_fds.clone();
        keep.push(params.reference_profile_fd);
        let status = self.run_profman(argv, uid, keep);

        let (mut need_to_compile, mut empty, mut clear_cur, mut clear_ref) = (false, false, false, false);
        if !w_exited(status) {
            cleanup_output_fd(reference.as_raw_fd());
        } else {
            match w_exitstatus(status) {
                PROFMAN_COMPILE => {
                    need_to_compile = true;
                    clear_cur = true;
                }
                PROFMAN_SKIP_NOT_ENOUGH_DELTA => {}
                PROFMAN_SKIP_EMPTY_PROFILES => empty = true,
                PROFMAN_BAD_PROFILES => {
                    clear_cur = true;
                    clear_ref = true;
                }
                // Temporary IO problem (e.g. locking): ignore.
                PROFMAN_ERROR_IO | PROFMAN_ERROR_LOCKING => {}
                PROFMAN_ERROR_DIFFERENT_VERSIONS => {
                    clear_cur = true;
                    clear_ref = true;
                }
                _ => {
                    // Unknown return code or error: unlink profiles.
                    clear_cur = true;
                    clear_ref = true;
                }
            }
        }
        drop(profiles);
        drop(reference);
        if clear_cur {
            if secondary {
                self.clear_current_profile(pkg, location, multiuser_get_user_id(uid), true);
            } else {
                self.clear_primary_current_profiles(pkg, location);
            }
        }
        if clear_ref {
            self.clear_reference_profile(pkg, location, secondary);
        }
        if need_to_compile {
            PROFILES_ANALYSIS_OPTIMIZE
        } else if empty {
            PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES
        } else {
            PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA
        }
    }

    /// `mergeProfiles`.
    pub fn merge_profiles(&self, uid: i32, pkg: &str, profile_name: &str) -> Res<i32> {
        check_package_name(pkg)?;
        self.with_pkg(pkg, || Ok(self.analyze_profiles(uid as u32, pkg, profile_name, false)))
    }

    /// `dumpProfiles`: `profman --dump-only` (or classes-and-methods) of the app's profiles into
    /// `<data>/misc/profman/<pkg>-<profile>.txt`.
    pub fn dump_profiles(&self, uid: i32, pkg: &str, profile_name: &str, code_path: &str, dump_classes_and_methods: bool) -> Res<bool> {
        check_package_name(pkg)?;
        check_path(code_path)?;
        self.with_pkg(pkg, || {
            let uid = uid as u32;
            let out_name = format!("{}/misc/profman/{pkg}-{profile_name}.txt", self.layout.data);
            let (profiles, reference) = self.open_profile_files(uid, pkg, profile_name, false);
            if reference.is_none() && profiles.is_empty() {
                return Ok(false); // no profiles to dump
            }
            let Ok(output) = open_raw(&out_name, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW, 0o644) else {
                return Ok(false);
            };
            if fchmod(output.as_raw_fd(), 0o644).is_err() {
                return Ok(false);
            }
            let Ok(apk) = open_raw(code_path, libc::O_RDONLY | libc::O_NOFOLLOW, 0) else { return Ok(false) };
            let params = ProfmanParams {
                reference_profile_fd: reference.as_ref().map_or(-1, |f| f.as_raw_fd()),
                profile_fds: profiles.iter().map(|f| f.as_raw_fd()).collect(),
                apk_fds: vec![apk.as_raw_fd()],
                dex_locations: vec![code_path.rsplit('/').next().unwrap_or(code_path).to_string()],
                dump: Some((dump_classes_and_methods, output.as_raw_fd())),
                ..Default::default()
            };
            let argv = build_profman_args(&self.profman_binary(), &params, &*self.props);
            let mut keep = params.profile_fds.clone();
            keep.extend([params.reference_profile_fd, params.apk_fds[0], output.as_raw_fd()].into_iter().filter(|f| *f >= 0));
            let status = self.run_profman(argv, uid, keep);
            if !w_exited(status) {
                cleanup_output_fd(output.as_raw_fd());
                return Ok(false);
            }
            Ok(true)
        })
    }

    /// `copySystemProfile`: copy a profile shipped in the system image over the app's reference
    /// profile, writing as the app (a forked child with its identity and the output's flock).
    pub fn copy_system_profile(&self, system_profile: &str, package_uid: i32, pkg: &str, profile_name: &str) -> Res<bool> {
        check_path(system_profile)?;
        if !system_profile.ends_with(".prof") {
            return Err(illegal_argument(format!("System profile path {system_profile} does not end with .prof")));
        }
        check_package_name(pkg)?;
        check_file_name(profile_name)?;
        if !profile_name.ends_with(".prof") {
            return Err(illegal_argument(format!("Profile name {profile_name} does not end with .prof")));
        }
        self.with_pkg(pkg, || {
            let uid = package_uid as u32;
            let Ok(in_fd) = open_raw(system_profile, libc::O_RDONLY | libc::O_NOFOLLOW, 0) else { return Ok(false) };
            let Some(out_fd) = self.open_reference_profile(uid, pkg, profile_name, true, false) else { return Ok(false) };
            let (inr, outr) = (in_fd.as_raw_fd(), out_fd.as_raw_fd());
            let mut body = |_c: &mut ChildCtx| -> ChildAction {
                if flock(outr, libc::LOCK_EX | libc::LOCK_NB).is_err() {
                    return ChildAction::Exit(1); // the app owning this profile is running
                }
                // SAFETY: truncating our own descriptor.
                let _ = unsafe { libc::ftruncate(outr, 0) };
                let mut buf = [0u8; 4096];
                loop {
                    // SAFETY: reading into a stack buffer.
                    let n = unsafe { libc::read(inr, buf.as_mut_ptr().cast(), buf.len()) };
                    if n <= 0 {
                        break;
                    }
                    let mut w = 0usize;
                    while w < n as usize {
                        // SAFETY: writing from a stack buffer.
                        let k = unsafe { libc::write(outr, buf.as_ptr().add(w).cast(), n as usize - w) };
                        if k <= 0 {
                            return ChildAction::Exit(1);
                        }
                        w += k as usize;
                    }
                }
                let _ = flock(outr, libc::LOCK_UN);
                ChildAction::Exit(0)
            };
            let r = self.profman_runner.run(ForkRequest {
                uid: Some(uid),
                background: false,
                timeout_ms: SHORT_TIMEOUT_MS,
                capture_stdout: false,
                rlimit_cpu_secs: None,
                work: ChildWork::Closure(&mut body),
                on_spawn: &mut |_| {},
            });
            if !w_exited(r.status) {
                cleanup_output_fd(outr);
                return Ok(false);
            }
            Ok(r.status == 0)
        })
    }

    /// `prepareAppProfile`: create the app's current profile (`0600`) and merge the profile of its
    /// dex metadata (`primary.prof` inside the `.dm`) into the reference profile with
    /// `profman --copy-and-update-profile-key`.
    pub fn prepare_app_profile(
        &self,
        pkg: &str,
        user_id: i32,
        app_id: i32,
        profile_name: &str,
        code_path: &str,
        dex_metadata: Option<&str>,
    ) -> Res<bool> {
        check_user_or_null(user_id)?;
        check_package_name(pkg)?;
        check_path(code_path)?;
        let lock_user = if user_id == USER_NULL { 0 } else { user_id as u32 };
        self.with_pkg_user(pkg, lock_user, || {
            let mut user = user_id;
            if user_id != USER_NULL {
                if user_id < 0 {
                    return Ok(false);
                }
                // Prepare the current profile.
                let uid = multiuser_get_uid(user_id as u32, app_id as u32);
                let Some(cur) = self.layout.current_profile_path(user_id as u32, pkg, profile_name, false) else {
                    return Ok(false);
                };
                if fs_prepare_file_strict(&*self.fs, &cur, 0o600, uid, uid) != 0 {
                    return Ok(false);
                }
            } else {
                // Prepare the reference profile as the system user.
                user = USER_SYSTEM;
            }
            // Is there a profile to install from the dex metadata?
            let Some(dm) = dex_metadata else { return Ok(true) };
            match self.fs.read_file(dm) {
                Ok(data) if zip_has_entry(&data, "primary.prof") => {}
                _ => return Ok(true),
            }
            let uid = multiuser_get_uid(user as u32, app_id as u32);
            let reference = self.open_reference_profile(uid, pkg, profile_name, true, false);
            let dm_fd = open_raw(dm, libc::O_RDONLY | libc::O_NOFOLLOW, 0).ok();
            let Ok(apk) = open_raw(code_path, libc::O_RDONLY | libc::O_NOFOLLOW, 0) else { return Ok(false) };
            let params = ProfmanParams {
                reference_profile_fd: reference.as_ref().map_or(-1, |f| f.as_raw_fd()),
                profile_fds: vec![dm_fd.as_ref().map_or(-1, |f| f.as_raw_fd())],
                apk_fds: vec![apk.as_raw_fd()],
                dex_locations: vec![code_path.to_string()],
                copy_and_update: true,
                ..Default::default()
            };
            let argv = build_profman_args(&self.profman_binary(), &params, &*self.props);
            let keep: Vec<i32> =
                [params.reference_profile_fd, params.profile_fds[0], params.apk_fds[0]].into_iter().filter(|f| *f >= 0).collect();
            // drop_capabilities(app_shared_gid): the shared gid is used as uid *and* gid
            let shared = multiuser_get_shared_gid(user as u32, app_id as u32).unwrap_or(uid);
            let status = self.run_profman(argv, shared, keep);
            if !w_exited(status) {
                if let Some(r) = &reference {
                    cleanup_output_fd(r.as_raw_fd());
                }
                return Ok(false);
            }
            Ok(true)
        })
    }

    /// `createProfileSnapshot`: aggregate all of an app's profiles (`app_id >= 0`), or those of all
    /// apps for the boot image (`app_id == -1`), into `<ref profile>.snapshot` (owned by system).
    pub fn create_profile_snapshot(&self, app_id: i32, pkg: &str, profile_name: &str, classpath: &str) -> Res<bool> {
        check_package_name(pkg)?;
        self.with_pkg(pkg, || {
            Ok(if app_id == -1 {
                self.create_boot_image_profile_snapshot(pkg, profile_name, classpath)
            } else {
                self.create_app_profile_snapshot(app_id as u32, pkg, profile_name, classpath)
            })
        })
    }

    fn open_classpath_files(&self, classpath: &str) -> Option<(Vec<OwnedFd>, Vec<String>)> {
        let (mut fds, mut locs) = (Vec::new(), Vec::new());
        for elem in classpath.split(':') {
            fds.push(open_raw(elem, libc::O_RDONLY, 0).ok()?);
            locs.push(elem.to_string());
        }
        Some((fds, locs))
    }

    fn open_snapshot_profile(&self, uid: u32, pkg: &str, name: &str) -> Option<OwnedFd> {
        let path = self.layout.snapshot_profile_path(pkg, name);
        open_profile(uid, &path, libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC, 0o600)
    }

    fn create_app_profile_snapshot(&self, app_id: u32, pkg: &str, profile_name: &str, classpath: &str) -> bool {
        let Some(shared) = multiuser_get_shared_gid(0, app_id) else { return false };
        let Some(snapshot) = self.open_snapshot_profile(AID_SYSTEM, pkg, profile_name) else { return false };
        let (mut profiles, reference) = self.open_profile_files(shared, pkg, profile_name, false);
        let Some(reference) = reference else { return false };
        if profiles.is_empty() {
            return false;
        }
        profiles.push(reference);
        let Some((apks, locs)) = self.open_classpath_files(classpath) else { return false };
        let params = ProfmanParams {
            reference_profile_fd: snapshot.as_raw_fd(),
            profile_fds: profiles.iter().map(|f| f.as_raw_fd()).collect(),
            apk_fds: apks.iter().map(|f| f.as_raw_fd()).collect(),
            dex_locations: locs,
            for_snapshot: true, // an app snapshot never uses the boot image profiles
            ..Default::default()
        };
        let argv = build_profman_args(&self.profman_binary(), &params, &*self.props);
        let mut keep = params.profile_fds.clone();
        keep.extend(params.apk_fds.iter().copied());
        keep.push(params.reference_profile_fd);
        let status = self.run_profman(argv, shared, keep);
        if !w_exited(status) {
            cleanup_output_fd(snapshot.as_raw_fd());
            return false;
        }
        w_exitstatus(status) == PROFMAN_SUCCESS
    }

    fn create_boot_image_profile_snapshot(&self, pkg: &str, profile_name: &str, classpath: &str) -> bool {
        // The reference profile directory for the android package might not be prepared: do it now.
        let dir = self.layout.primary_reference_profile_package_dir(pkg);
        if fs_prepare_dir(&*self.fs, &dir, 0o770, AID_SYSTEM, AID_SYSTEM) != 0 {
            return false;
        }
        if classpath.is_empty() {
            return false;
        }
        let Some(snapshot) = self.open_snapshot_profile(AID_SYSTEM, pkg, profile_name) else { return false };
        // All non empty profiles: a best effort, errors while collecting are not fatal.
        let (profiles, _ok) = collect_profiles(&*self.fs, &self.layout);
        if profiles.is_empty() {
            return true;
        }
        let Some((apks, locs)) = self.open_classpath_files(classpath) else { return false };
        if apks.is_empty() {
            return false;
        }
        // Aggregate in batches so as not to open a huge amount of files.
        for batch in profiles.chunks(10) {
            let fds: Vec<OwnedFd> = batch.iter().filter_map(|p| open_profile(AID_SYSTEM, p, libc::O_RDONLY, 0)).collect();
            // We aggregate (read & write) into the same fd several times: rewind every time.
            // SAFETY: lseek on our descriptor.
            if unsafe { libc::lseek(snapshot.as_raw_fd(), 0, libc::SEEK_SET) } < 0 {
                return false;
            }
            let params = ProfmanParams {
                reference_profile_fd: snapshot.as_raw_fd(),
                profile_fds: fds.iter().map(|f| f.as_raw_fd()).collect(),
                apk_fds: apks.iter().map(|f| f.as_raw_fd()).collect(),
                dex_locations: locs.clone(),
                for_snapshot: true,
                for_boot_image: true,
                ..Default::default()
            };
            let argv = build_profman_args(&self.profman_binary(), &params, &*self.props);
            let mut keep = params.profile_fds.clone();
            keep.extend(params.apk_fds.iter().copied());
            keep.push(params.reference_profile_fd);
            let status = self.run_profman(argv, AID_SYSTEM, keep);
            if !w_exited(status) {
                cleanup_output_fd(snapshot.as_raw_fd());
                return false;
            }
            if w_exitstatus(status) != PROFMAN_SUCCESS {
                return false;
            }
        }
        true
    }

    /// `destroyProfileSnapshot`.
    pub fn destroy_profile_snapshot(&self, pkg: &str, profile_name: &str) -> Res<()> {
        check_package_name(pkg)?;
        check_file_name(profile_name)?; // (hardening: the original would take a path with `..`)
        self.with_pkg(pkg, || {
            let p = self.layout.snapshot_profile_path(pkg, profile_name);
            match self.fs.unlink(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
                Err(e) => Err(error_io(&e, format!("Failed to destroy profile snapshot for {pkg}:{profile_name}"))),
            }
        })
    }

    // -- clearing / destroying ---------------------------------------------------------------------

    /// `clearAppProfiles`: empty (not delete) the reference and all current profiles named `profile_name`.
    pub fn clear_app_profiles(&self, pkg: &str, profile_name: &str) -> Res<()> {
        check_package_name(pkg)?;
        check_file_name(profile_name)?;
        if !profile_name.ends_with(".prof") {
            return Err(illegal_argument(format!("Profile name {profile_name} does not end with .prof")));
        }
        self.with_pkg(pkg, || {
            let mut res = Ok(());
            if !self.clear_reference_profile(pkg, profile_name, false) {
                res = Err(error_code(libc::EIO, format!("Failed to clear reference profile for {pkg}")));
            }
            if !self.clear_primary_current_profiles(pkg, profile_name) {
                res = Err(error_code(libc::EIO, format!("Failed to clear current profiles for {pkg}")));
            }
            res
        })
    }

    /// `destroyAppProfiles`: delete the app's profile dirs of all users and the reference one.
    pub fn destroy_app_profiles(&self, pkg: &str) -> Res<()> {
        check_package_name(pkg)?;
        self.with_pkg(pkg, || {
            let mut res = Ok(());
            for u in get_known_users(&*self.fs, &self.layout, None) {
                if self.destroy_app_current_profiles(pkg, u) != 0 {
                    res = Err(error_code(libc::EIO, format!("Failed to destroy current profiles for {pkg}")));
                }
            }
            if self.destroy_app_reference_profile(pkg) != 0 {
                res = Err(error_code(libc::EIO, format!("Failed to destroy reference profile for {pkg}")));
            }
            res
        })
    }

    /// `deleteReferenceProfile`: unlink the reference profile of an app (primary dex only).
    pub fn delete_reference_profile(&self, pkg: &str, profile_name: &str) -> Res<()> {
        check_package_name(pkg)?;
        check_file_name(profile_name)?; // (hardening: the original would take a path with `..`)
        self.with_pkg(pkg, || {
            let Some(p) = self.layout.reference_profile_path(pkg, profile_name, false) else {
                return Err(error_code(libc::EINVAL, "bad profile name"));
            };
            match self.fs.unlink(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
                Err(e) => Err(error_io(&e, format!("Failed to delete profile {profile_name} for {pkg}"))),
            }
        })
    }
}
