//! Secondary dex files (dex files an app loads from its own data dir): `reconcileSecondaryDexFile`
//! and `hashSecondaryDexFile`. Both run in a forked child that has the *app's* identity
//! (`Spawner::run` with `uid`), so that a symlink or path trick by the app cannot make installd
//! delete or read something the app itself could not.

use crate::dexopt::SHORT_TIMEOUT_MS;
use crate::exec::*;
use crate::layout::*;
use crate::ops::Installd;
use crate::sha256::sha256;
use crate::types::*;
use crate::validate::*;

// ReconcileSecondaryDexResult
const RECONCILE_EXISTS: i32 = 0;
const RECONCILE_CLEANED_UP: i32 = 1;
const RECONCILE_VALIDATION_ERROR: i32 = 2;
const RECONCILE_CLEANUP_ERROR: i32 = 3;
const RECONCILE_ACCESS_IO_ERROR: i32 = 4;

impl Installd {
    fn child_run(&self, uid: u32, capture: bool, body: &mut dyn FnMut(&mut ChildCtx) -> ChildAction) -> ForkResult {
        self.dex_runner.run(ForkRequest {
            uid: Some(uid),
            background: false,
            timeout_ms: SHORT_TIMEOUT_MS,
            capture_stdout: capture,
            rlimit_cpu_secs: None,
            work: ChildWork::Closure(body),
            on_spawn: &mut |_| {},
        })
    }

    /// `reconcileSecondaryDexFile`: does the secondary dex still exist? If not, delete its
    /// compiler artifacts (oat, vdex, art, profiles) for every `isa` and the empty `oat` dirs.
    /// Returns whether the dex file exists.
    #[allow(unused_assignments)] // the `result =` of the left-over profile is the original's
    pub fn reconcile_secondary_dex_file(
        &self,
        dex_path: &str,
        pkg: &str,
        uid: i32,
        isas: &[String],
        volume_uuid: Option<&str>,
        storage_flag: i32,
    ) -> Res<bool> {
        check_uuid(volume_uuid)?;
        check_package_name(pkg)?;
        check_path(dex_path)?;
        let uid = uid as u32;
        let user = crate::ids::multiuser_get_user_id(uid);
        self.with_pkg_user(pkg, user, || {
            if isas.is_empty() || (storage_flag != FLAG_STORAGE_CE && storage_flag != FLAG_STORAGE_DE) {
                return Err(error_code(libc::EINVAL, "reconcile_secondary_dex_file called with invalid arguments"));
            }
            let ce = storage_flag == FLAG_STORAGE_CE;
            let legacy = self.legacy_data_data();
            let mut body = |_c: &mut ChildCtx| -> ChildAction {
                if !self.layout.validate_secondary_dex_path(pkg, dex_path, volume_uuid, uid, ce, legacy) {
                    return ChildAction::Exit(RECONCILE_VALIDATION_ERROR);
                }
                match self.fs.access_read(dex_path) {
                    Ok(()) => return ChildAction::Exit(RECONCILE_EXISTS),
                    Err(e) => match e.raw_os_error() {
                        Some(libc::ENOENT) => {} // does not exist: proceed with cleaning
                        Some(libc::EACCES) => return ChildAction::Exit(RECONCILE_VALIDATION_ERROR),
                        _ => return ChildAction::Exit(RECONCILE_ACCESS_IO_ERROR),
                    },
                }
                // The secondary dex does not exist anymore: clear any generated files.
                let unlink_if_exists = |p: &str| match self.fs.unlink(p) {
                    Ok(()) => true,
                    Err(e) => e.raw_os_error() == Some(libc::ENOENT),
                };
                let rmdir_if_empty = |p: &str| match self.fs.rmdir(p) {
                    Ok(()) => true,
                    Err(e) => matches!(e.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENOTEMPTY)),
                };
                let mut result = true;
                for isa in isas {
                    let Some((oat_dir, oat_isa_dir, oat_path)) = self.layout.secondary_dex_oat_layout(dex_path, isa) else {
                        return ChildAction::Exit(RECONCILE_VALIDATION_ERROR);
                    };
                    // oat/vdex/art
                    result = unlink_if_exists(&oat_path) && result;
                    if let Some(v) = vdex_path_for_oat(&oat_path) {
                        result = unlink_if_exists(&v) && result;
                    }
                    if let Some(i) = image_path_for_oat(&oat_path) {
                        result = unlink_if_exists(&i) && result;
                    }
                    // profiles
                    if let Some(c) = self.layout.current_profile_path(user, pkg, dex_path, true) {
                        result = unlink_if_exists(&c) && result;
                    }
                    if let Some(r) = self.layout.reference_profile_path(pkg, dex_path, true) {
                        result = unlink_if_exists(&r) && result;
                    }
                    // The location of the current profile was changed once: remove old left-overs too.
                    // (As in the original, this assignment overrides the results above.)
                    result = unlink_if_exists(&format!("{dex_path}.prof"));
                    // Try removing the directories as well, they might be empty.
                    result = rmdir_if_empty(&oat_isa_dir) && result;
                    result = rmdir_if_empty(&oat_dir) && result;
                }
                ChildAction::Exit(if result { RECONCILE_CLEANED_UP } else { RECONCILE_ACCESS_IO_ERROR })
            };
            let r = self.child_run(uid, false, &mut body);
            let code = if w_exited(r.status) { w_exitstatus(r.status) } else { -1 };
            match code {
                // If we couldn't validate assume the dex file does not exist (purges the PM entry).
                RECONCILE_CLEANED_UP | RECONCILE_VALIDATION_ERROR => Ok(false),
                RECONCILE_EXISTS => Ok(true),
                // An IO error (try again later) or anything unexpected.
                RECONCILE_ACCESS_IO_ERROR | RECONCILE_CLEANUP_ERROR => Err(error_code(libc::EIO, "reconcile secondary dex failed")),
                _ => Err(error_code(libc::EIO, format!("Unexpected code from reconcile_secondary_dex_file: {code}"))),
            }
        })
    }

    /// `hashSecondaryDexFile`: the SHA-256 of a secondary dex, read as the app; an empty array if
    /// the file does not exist or is not readable by the app.
    pub fn hash_secondary_dex_file(
        &self,
        dex_path: &str,
        pkg: &str,
        uid: i32,
        volume_uuid: Option<&str>,
        storage_flag: i32,
    ) -> Res<Vec<u8>> {
        check_uuid(volume_uuid)?;
        check_package_name(pkg)?;
        check_path(dex_path)?;
        if storage_flag != FLAG_STORAGE_CE && storage_flag != FLAG_STORAGE_DE {
            return Err(error_code(libc::EINVAL, "hash_secondary_dex_file called with invalid storage_flag"));
        }
        let ce = storage_flag == FLAG_STORAGE_CE;
        let uid = uid as u32;
        let legacy = self.legacy_data_data();
        // (the original takes no lock: it never modifies the filesystem)
        let mut body = |c: &mut ChildCtx| -> ChildAction {
            if !self.layout.validate_secondary_dex_path(pkg, dex_path, volume_uuid, uid, ce, legacy) {
                return ChildAction::Exit(codes::HASH_VALIDATE_PATH);
            }
            // O_NOFOLLOW: a symlink is not opened
            if self.fs.lstat(dex_path).is_ok_and(|s| s.is_symlink()) {
                return ChildAction::Exit(codes::HASH_OPEN_PATH);
            }
            match self.fs.read_file(dex_path) {
                Ok(data) => {
                    c.out = sha256(&data).to_vec();
                    ChildAction::Exit(0)
                }
                // not an error: the file is not (any more) there for the app
                Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES) | Some(libc::ENOENT)) => ChildAction::Exit(0),
                Err(_) => ChildAction::Exit(codes::HASH_OPEN_PATH),
            }
        };
        let r = self.child_run(uid, true, &mut body);
        let hash = if r.stdout.len() == 32 { r.stdout } else { Vec::new() };
        if r.status == 0 { Ok(hash) } else { Err(error_code(libc::EIO, "hashing the secondary dex failed")) }
    }
}
