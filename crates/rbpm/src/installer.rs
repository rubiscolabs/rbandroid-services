//! `PackageInstallerService` / `PackageInstallerSession` (the core of `IPackageInstaller` and
//! `IPackageInstallerSession`): sessions, staged file names, commit with the status codes
//! `STATUS_SUCCESS` / `STATUS_PENDING_USER_ACTION` / `STATUS_FAILURE_*`, abandon, progress, expiry,
//! uninstall through the installer, and the user-confirmation round trip with the Rubisco shell.
//!
//! The commit is synchronous (Android verifies and installs on a handler thread; the observable order of
//! status/callback events is the same). Not supported (the same `IllegalArgumentException`
//! `PackageInstallerService` raises for unsupported configs): multi-package sessions, staged (APEX /
//! rollback-capable) sessions, data loaders / incremental installs, pre-approval.

use crate::consts::*;
use crate::delete::PendingUninstall;
use crate::host::*;
use crate::install::*;
use crate::intent::Intent;
use crate::json::Json;
use crate::model::*;
use crate::pm::*;
use crate::status::*;
use std::collections::BTreeMap;

pub const SESSIONS_FILE: &str = "sessions.json";
/// `MAX_AGE_MILLIS`: 3 days.
pub const MAX_AGE_MILLIS: i64 = 3 * 24 * 3600 * 1000;
pub const MAX_ACTIVE_SESSIONS_WITH_PERMISSION: usize = 1024;
pub const MAX_ACTIVE_SESSIONS_NO_PERMISSION: usize = 50;
/// `SilentUpdatePolicy`: at most one silent update per installer/package every 30 s.
pub const SILENT_UPDATE_THROTTLE_MS: i64 = 30_000;
pub const INVALID_ID: i32 = -1;
/// `SessionParams.MAX_URI_LENGTH`.
pub const MAX_URI_LENGTH: usize = 2048;

/// `PackageInstaller.SessionParams`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionParams {
    pub mode: i32,
    pub install_flags: i32,
    pub install_location: i32,
    pub install_reason: i32,
    pub install_scenario: i32,
    pub size_bytes: i64,
    pub app_package_name: Option<String>,
    pub app_label: Option<String>,
    /// `Intent.EXTRA_ORIGINATING_URI` equivalent (`originatingUri.toString()`), at most [`MAX_URI_LENGTH`].
    pub originating_uri: Option<String>,
    pub originating_uid: i32,
    pub referrer_uri: Option<String>,
    pub abi_override: Option<String>,
    pub volume_uuid: Option<String>,
    pub whitelisted_restricted_permissions: Vec<String>,
    pub installer_package_name: Option<String>,
    pub is_multi_package: bool,
    pub is_staged: bool,
    pub package_source: i32,
    pub required_installed_version_code: i64,
    pub require_user_action: i32,
    pub force_queryable_override: bool,
    pub application_enabled_setting_persistent: bool,
}

impl SessionParams {
    pub fn new(mode: i32) -> SessionParams {
        SessionParams {
            mode,
            install_flags: INSTALL_ALL_WHITELIST_RESTRICTED_PERMISSIONS,
            install_location: INSTALL_LOCATION_INTERNAL_ONLY,
            install_reason: INSTALL_REASON_UNKNOWN,
            install_scenario: INSTALL_SCENARIO_DEFAULT,
            size_bytes: -1,
            app_package_name: None,
            app_label: None,
            originating_uri: None,
            originating_uid: -1,
            referrer_uri: None,
            abi_override: None,
            volume_uuid: None,
            whitelisted_restricted_permissions: vec![],
            installer_package_name: None,
            is_multi_package: false,
            is_staged: false,
            package_source: PACKAGE_SOURCE_UNSPECIFIED,
            required_installed_version_code: VERSION_CODE_HIGHEST,
            require_user_action: USER_ACTION_UNSPECIFIED,
            force_queryable_override: false,
            application_enabled_setting_persistent: false,
        }
    }
    pub fn full() -> SessionParams {
        SessionParams::new(MODE_FULL_INSTALL)
    }
    pub fn inherit_existing(package: &str) -> SessionParams {
        let mut p = SessionParams::new(MODE_INHERIT_EXISTING);
        p.app_package_name = Some(package.to_string());
        p
    }
}

/// `PackageInstaller.SessionInfo` (what `getSessionInfo`/`getAllSessions`/`getMySessions` return).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub session_id: i32,
    pub user_id: i32,
    pub installer_package_name: Option<String>,
    pub installer_uid: i32,
    pub resolved_base_path: Option<String>,
    pub progress: f32,
    pub sealed: bool,
    pub active: bool,
    pub mode: i32,
    pub install_reason: i32,
    pub install_scenario: i32,
    pub size_bytes: i64,
    pub app_package_name: Option<String>,
    pub app_label: Option<String>,
    pub is_preapproval_requested: bool,
    pub install_location: i32,
    pub originating_uri: Option<String>,
    pub originating_uid: i32,
    pub referrer_uri: Option<String>,
    pub install_flags: i32,
    pub is_multi_package: bool,
    pub is_staged: bool,
    pub parent_session_id: i32,
    pub child_session_ids: Vec<i32>,
    pub is_committed: bool,
    pub created_millis: i64,
    pub updated_millis: i64,
    pub require_user_action: i32,
    pub package_source: i32,
    pub whitelisted_restricted_permissions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Files can be written.
    Open,
    /// Sealed (committed) and waiting for the user.
    PendingUserAction,
    /// Finished (success or failure); kept only briefly for `Finished` delivery.
    Finished,
}

#[derive(Debug, Clone)]
pub(crate) struct Session {
    pub id: i32,
    pub user_id: i32,
    pub installer_package_name: Option<String>,
    pub installer_uid: i32,
    pub params: SessionParams,
    pub stage_dir: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub client_progress: f32,
    pub internal_progress: f32,
    pub reported_progress: f32,
    pub active_count: i32,
    /// File names opened for writing (`getNames`).
    pub names: Vec<String>,
    pub removed_splits: Vec<String>,
    pub sealed: bool,
    pub committed: bool,
    pub state: SessionState,
    pub receiver: Option<IntentSenderId>,
    pub permissions_accepted: bool,
    pub resolved_base_path: Option<String>,
    pub result: Option<(i32, Option<String>)>,
    /// `requestUserPreapproval`: set once the installer asked (`mPreapprovalRequested`)
    pub preapproval: Option<Preapproval>,
}

/// `PreapprovalDetails` + the status receiver of `requestUserPreapproval` (`mPreapprovalDetails`, `mPreapprovalRemoteStatusReceiver`).
#[derive(Debug, Clone)]
pub struct Preapproval {
    pub package_name: Option<String>,
    pub label: Option<String>,
    pub receiver: IntentSenderId,
    /// the confirmation was asked and not answered yet
    pub pending: bool,
}

/// Installer service state.
#[derive(Debug, Default)]
pub struct InstallerState {
    pub(crate) sessions: BTreeMap<i32, Session>,
    /// (installer package, target package) -> last silent update time.
    silent_updates: BTreeMap<(String, String), i64>,
    next_uninstall_token: i32,
}

impl InstallerState {
    pub(crate) fn live_stage_dirs(&self) -> Vec<String> {
        self.sessions.values().filter(|s| s.state != SessionState::Finished).map(|s| s.stage_dir.clone()).collect()
    }
    pub fn session_ids(&self) -> Vec<i32> {
        self.sessions.keys().copied().collect()
    }
}

/// What `open_write` / `open_read` give the adapter: the file to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    pub path: String,
    pub offset_bytes: i64,
    pub length_bytes: i64,
}

/// Not an APK of a session: `.removed` markers (`REMOVE_MARKER_EXTENSION`), `.dm` dex metadata, `.fsv_sig`, `.digests`, `.digests.signature`.
fn is_session_side_file(name: &str) -> bool {
    [".removed", ".dm", ".fsv_sig", ".digests", ".digests.signature"].iter().any(|x| name.ends_with(x))
}

fn valid_ext_filename(name: &str) -> bool {
    // `FileUtils.isValidExtFilename`: no path separators, not "." / "..", no control chars, <= 255 bytes
    !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains('/') && !name.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}')
}

fn split_file_name(split: Option<&str>) -> String {
    match split {
        None => "base.apk".to_string(),
        Some(s) => format!("split_{s}.apk"),
    }
}

impl PackageManager {
    fn session_ref(&self, id: i32) -> Option<&Session> {
        self.installer.sessions.get(&id)
    }

    fn owned_session(&self, caller: Caller, id: i32) -> PmResult<&Session> {
        match self.installer.sessions.get(&id) {
            Some(s) if caller.is_system_or_root() || s.installer_uid == caller.uid => Ok(s),
            _ => Err(PmError::Security(format!("Caller has no access to session {id}"))),
        }
    }

    fn info_of(&self, s: &Session) -> SessionInfo {
        SessionInfo {
            session_id: s.id,
            user_id: s.user_id,
            installer_package_name: s.installer_package_name.clone(),
            installer_uid: s.installer_uid,
            resolved_base_path: s.resolved_base_path.clone(),
            progress: self.progress_of(s),
            sealed: s.sealed,
            active: s.active_count > 0,
            mode: s.params.mode,
            install_reason: s.params.install_reason,
            install_scenario: s.params.install_scenario,
            size_bytes: s.params.size_bytes,
            app_package_name: s.preapproval.as_ref().and_then(|p| p.package_name.clone()).or_else(|| s.params.app_package_name.clone()),
            app_label: s.preapproval.as_ref().and_then(|p| p.label.clone()).or_else(|| s.params.app_label.clone()),
            is_preapproval_requested: s.preapproval.is_some(),
            install_location: s.params.install_location,
            originating_uri: s.params.originating_uri.clone(),
            originating_uid: s.params.originating_uid,
            referrer_uri: s.params.referrer_uri.clone(),
            install_flags: s.params.install_flags,
            is_multi_package: s.params.is_multi_package,
            is_staged: s.params.is_staged,
            parent_session_id: INVALID_ID,
            child_session_ids: vec![],
            is_committed: s.committed,
            created_millis: s.created_ms,
            updated_millis: s.updated_ms,
            require_user_action: s.params.require_user_action,
            package_source: s.params.package_source,
            whitelisted_restricted_permissions: s.params.whitelisted_restricted_permissions.clone(),
        }
    }

    /// `computeProgressLocked`: the client reports 80% of the bar, the install itself 20%.
    fn progress_of(&self, s: &Session) -> f32 {
        (s.client_progress * 0.8 + s.internal_progress * 0.2).clamp(0.0, 1.0)
    }

    fn publish_progress(&mut self, id: i32, force: bool) {
        let Some(s) = self.installer.sessions.get_mut(&id) else { return };
        let p = (s.client_progress * 0.8 + s.internal_progress * 0.2).clamp(0.0, 1.0);
        if force || (p - s.reported_progress).abs() >= 0.01 {
            s.reported_progress = p;
            self.host.session_event(SessionEvent::ProgressChanged(id, p));
            self.write_sessions();
        }
    }

    fn write_sessions(&mut self) {
        let arr: Vec<Json> = self
            .installer
            .sessions
            .values()
            .filter(|s| s.state != SessionState::Finished && !s.committed)
            .map(|s| {
                Json::obj()
                    .with("id", s.id)
                    .with("user", s.user_id)
                    .with("installer", s.installer_package_name.clone())
                    .with("uid", s.installer_uid)
                    .with("stage", s.stage_dir.as_str())
                    .with("created", s.created_ms)
                    .with("updated", s.updated_ms)
                    .with("mode", s.params.mode)
                    .with("flags", s.params.install_flags)
                    .with("reason", s.params.install_reason)
                    .with("size", s.params.size_bytes)
                    .with("pkg", s.params.app_package_name.clone())
                    .with("label", s.params.app_label.clone())
                    .with("loc", s.params.install_location)
                    .with("req", s.params.require_user_action)
                    .with("src", s.params.package_source)
                    .with("abi", s.params.abi_override.clone())
                    .with("ouri", s.params.originating_uri.clone())
                    .with("ouid", s.params.originating_uid)
                    .with("ruri", s.params.referrer_uri.clone())
                    .with("reqver", s.params.required_installed_version_code)
                    .with("sealed", s.sealed)
                    .with("names", &s.names)
                    .with("removed", &s.removed_splits)
                    .with("progress", Json::Int((s.client_progress * 1_000_000.0) as i64))
            })
            .collect();
        let j = Json::obj().with("sessions", arr);
        if let Err(e) = self.store.write(SESSIONS_FILE, &j.to_string_pretty()) {
            self.warn(format!("failed to write sessions: {e}"));
        }
    }

    /// Restore the uncommitted sessions persisted by a previous run (`readSessionsLocked`), dropping the
    /// expired ones. Call before [`PackageManager::boot`] so their stage dirs survive the cleanup.
    pub fn load_sessions(&mut self) {
        let Some(j) = self.store.read(SESSIONS_FILE).and_then(|t| Json::parse(&t).ok()) else { return };
        let now = self.host.now_ms();
        for s in j.arr("sessions") {
            let mut params = SessionParams::new(s.i("mode", MODE_FULL_INSTALL as i64) as i32);
            params.install_flags = s.i("flags", 0) as i32;
            params.install_reason = s.i("reason", 0) as i32;
            params.size_bytes = s.i("size", -1);
            params.app_package_name = s.s("pkg");
            params.app_label = s.s("label");
            params.install_location = s.i("loc", 1) as i32;
            params.require_user_action = s.i("req", 0) as i32;
            params.package_source = s.i("src", 0) as i32;
            params.abi_override = s.s("abi");
            params.originating_uri = s.s("ouri");
            params.originating_uid = s.i("ouid", -1) as i32;
            params.referrer_uri = s.s("ruri");
            params.required_installed_version_code = s.i("reqver", -1);
            let sess = Session {
                id: s.i("id", 0) as i32,
                user_id: s.i("user", 0) as i32,
                installer_package_name: s.s("installer"),
                installer_uid: s.i("uid", 0) as i32,
                params,
                stage_dir: s.str_or("stage", ""),
                created_ms: s.i("created", 0),
                updated_ms: s.i("updated", 0),
                client_progress: s.i("progress", 0) as f32 / 1_000_000.0,
                internal_progress: 0.0,
                reported_progress: 0.0,
                active_count: 0,
                names: s.strs("names"),
                removed_splits: s.strs("removed"),
                sealed: s.b("sealed", false),
                committed: false,
                state: SessionState::Open,
                receiver: None,
                permissions_accepted: false,
                resolved_base_path: None,
                result: None,
                preapproval: None,
            };
            if now - sess.created_ms >= MAX_AGE_MILLIS {
                let _ = self.host.remove_all(&sess.stage_dir);
                continue;
            }
            self.installer.sessions.insert(sess.id, sess);
        }
    }

    // ---- IPackageInstaller ------------------------------------------------------------------------------

    /// `createSession(params, installerPackageName, installerAttributionTag, userId)`.
    pub fn create_session(&mut self, caller: Caller, mut params: SessionParams, installer_package_name: Option<&str>, user_id: i32) -> PmResult<i32> {
        if !self.user_exists(user_id) {
            return Err(PmError::IllegalArgument(format!("Unknown user {user_id}")));
        }
        let privileged = caller.is_system_or_root_or_shell() || self.host.check_uid_permission(caller.uid, "android.permission.INSTALL_PACKAGES");
        if params.install_reason == INSTALL_REASON_ROLLBACK && !self.host.check_uid_permission(caller.uid, "android.permission.MANAGE_ROLLBACKS") && !caller.is_system_or_root() {
            return Err(PmError::Security("INSTALL_REASON_ROLLBACK requires the MANAGE_ROLLBACKS permission or the TEST_MANAGE_ROLLBACKS permission".into()));
        }
        if let Some(n) = &params.app_package_name {
            if !is_valid_package_name(n) {
                params.app_package_name = None;
            }
        }
        if params.installer_package_name.as_ref().is_some_and(|n| !is_valid_package_name(n)) {
            params.installer_package_name = None;
        }
        let mut installer = installer_package_name.filter(|n| is_valid_package_name(n)).map(|s| s.to_string());
        let requested_installer = params.installer_package_name.clone().or(installer.clone());
        if caller.is_system_or_root_or_shell() && caller.uid != SYSTEM_UID {
            params.install_flags |= INSTALL_FROM_ADB;
            installer = Some("com.android.shell".to_string());
        } else {
            if caller.uid != SYSTEM_UID {
                // the supplied installer package must belong to the caller
                match &installer {
                    Some(i) if self.packages_for_uid_internal(caller.uid).contains(i) => {}
                    _ => return Err(PmError::Security(format!("Package {} does not belong to {}", installer.clone().unwrap_or_default(), caller.uid))),
                }
            }
            if requested_installer != installer && !privileged {
                match &requested_installer {
                    Some(r) if self.packages_for_uid_internal(caller.uid).contains(r) => {}
                    _ => return Err(PmError::Security(format!("Package {} does not belong to {}", requested_installer.clone().unwrap_or_default(), caller.uid))),
                }
            }
            params.install_flags &= !(INSTALL_FROM_ADB | INSTALL_ALL_USERS | INSTALL_ARCHIVED);
            params.install_flags |= INSTALL_REPLACE_EXISTING;
            if !self.host.check_uid_permission(caller.uid, "android.permission.INSTALL_TEST_ONLY_PACKAGE") {
                params.install_flags &= !INSTALL_ALLOW_TEST;
            }
        }
        // the real installer of record (a privileged caller may name another)
        let installer_of_record = if requested_installer.is_some() && privileged { requested_installer.clone() } else { installer.clone() };
        if self.cfg.debuggable_build || caller.is_system_or_root() {
            params.install_flags |= INSTALL_ALLOW_DOWNGRADE;
        } else {
            params.install_flags &= !INSTALL_ALLOW_DOWNGRADE;
        }
        if params.install_flags & INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK != 0 && !caller.is_system_or_root_or_shell() && !self.cfg.debuggable_build {
            params.install_flags &= !INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK;
        }
        if params.install_flags & INSTALL_INSTANT_APP != 0 && !caller.is_system_or_root_or_shell() {
            return Err(PmError::Security("Only system apps could use the PackageManager.INSTALL_INSTANT_APP flag.".into()));
        }
        if params.originating_uri.as_ref().is_some_and(|u| u.len() > MAX_URI_LENGTH) {
            return Err(PmError::IllegalArgument(format!("Originating URI exceeds {MAX_URI_LENGTH} length limit")));
        }
        if params.referrer_uri.as_ref().is_some_and(|u| u.len() > MAX_URI_LENGTH) {
            return Err(PmError::IllegalArgument(format!("Referrer URI exceeds {MAX_URI_LENGTH} length limit")));
        }
        if params.is_multi_package {
            return Err(PmError::IllegalArgument("Multi-package sessions are not supported".into()));
        }
        if params.is_staged {
            if !privileged {
                return Err(PmError::Security("Neither user nor current process has android.permission.INSTALL_PACKAGES".into()));
            }
            return Err(PmError::IllegalArgument("Staged sessions are not supported".into()));
        }
        if params.install_flags & INSTALL_APEX != 0 {
            return Err(PmError::IllegalArgument("This device doesn't support the installation of APEX files".into()));
        }
        if params.install_flags & INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS != 0 && !self.host.check_uid_permission(caller.uid, "android.permission.INSTALL_GRANT_RUNTIME_PERMISSIONS") && !caller.is_system_or_root() {
            return Err(PmError::Security("You need the android.permission.INSTALL_GRANT_RUNTIME_PERMISSIONS permission to use the PackageManager.INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS flag".into()));
        }
        match params.mode {
            MODE_FULL_INSTALL | MODE_INHERIT_EXISTING => {}
            m => return Err(PmError::IllegalArgument(format!("Invalid install mode: {m}"))),
        }
        if params.mode == MODE_INHERIT_EXISTING && params.app_package_name.is_none() {
            return Err(PmError::IllegalArgument("INHERIT_EXISTING requires an appPackageName".into()));
        }
        params.install_flags |= INSTALL_INTERNAL;
        if params.forced_queryable_check(caller) {
            params.force_queryable_override = false;
        }
        // too many sessions?
        let active = self.installer.sessions.values().filter(|s| s.installer_uid == caller.uid && s.state != SessionState::Finished).count();
        let limit = if privileged { MAX_ACTIVE_SESSIONS_WITH_PERMISSION } else { MAX_ACTIVE_SESSIONS_NO_PERMISSION };
        if active >= limit {
            return Err(PmError::IllegalState(format!("Too many active sessions for UID {}", caller.uid)));
        }
        let id = loop {
            let c = (self.rng.next() % (i32::MAX as u64 - 1)) as i32 + 1;
            if !self.installer.sessions.contains_key(&c) {
                break c;
            }
        };
        let stage_dir = format!("{}/vmdl{}.tmp", self.cfg.app_dir, id);
        if let Err(e) = self.host.mkdirs(&stage_dir) {
            return Err(PmError::IllegalState(format!("Failed to create stage dir: {}", e.message)));
        }
        let now = self.host.now_ms();
        let sess = Session {
            id,
            user_id,
            installer_package_name: installer_of_record,
            installer_uid: caller.uid,
            params,
            stage_dir,
            created_ms: now,
            updated_ms: now,
            client_progress: 0.0,
            internal_progress: 0.0,
            reported_progress: 0.0,
            active_count: 0,
            names: vec![],
            removed_splits: vec![],
            sealed: false,
            committed: false,
            state: SessionState::Open,
            receiver: None,
            permissions_accepted: false,
            resolved_base_path: None,
            result: None,
            preapproval: None,
        };
        self.installer.sessions.insert(id, sess);
        self.host.session_event(SessionEvent::Created(id));
        self.write_sessions();
        Ok(id)
    }

    /// `updateSessionAppLabel`.
    pub fn update_session_app_label(&mut self, caller: Caller, id: i32, label: &str) -> PmResult<()> {
        self.owned_session(caller, id)?;
        let s = self.installer.sessions.get_mut(&id).unwrap();
        s.params.app_label = Some(label.chars().take(500).collect());
        self.host.session_event(SessionEvent::BadgingChanged(id));
        Ok(())
    }

    /// `updateSessionAppIcon` (the bitmap itself is the adapter's).
    pub fn update_session_app_icon(&mut self, caller: Caller, id: i32) -> PmResult<()> {
        self.owned_session(caller, id)?;
        self.host.session_event(SessionEvent::BadgingChanged(id));
        Ok(())
    }

    /// `abandonSession(sessionId)`.
    pub fn abandon_session(&mut self, caller: Caller, id: i32) -> PmResult<()> {
        self.owned_session(caller, id)?;
        self.finish_session(id, INSTALL_FAILED_ABORTED, Some("Session was abandoned".into()), None, false);
        Ok(())
    }

    /// The installer app was force-stopped (or died): its unfinished sessions are abandoned, which also cancels the dialogs the shell shows for them
    /// (`SessionEvent::Finished` -> `ShellPrompt::cancel_user_confirmation`). `only_awaiting_user`: only the committed sessions that wait for the user
    /// (a died installer keeps the sessions it is still writing). Returns how many.
    pub fn abandon_sessions_of_installer(&mut self, package: &str, only_awaiting_user: bool) -> usize {
        let ids: Vec<i32> = self
            .installer
            .sessions
            .iter()
            .filter(|(_, s)| {
                let live = if only_awaiting_user { s.state == SessionState::PendingUserAction } else { s.state != SessionState::Finished };
                live && s.installer_package_name.as_deref() == Some(package)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in &ids {
            self.finish_session(*id, INSTALL_FAILED_ABORTED, Some("The installer was stopped".into()), None, false);
        }
        ids.len()
    }

    /// `openSession(sessionId)` -> marks the session active until `close_session`.
    pub fn open_session(&mut self, caller: Caller, id: i32) -> PmResult<()> {
        let s = self.owned_session(caller, id)?;
        if s.state == SessionState::Finished {
            return Err(PmError::Security(format!("Caller has no access to session {id}")));
        }
        let was = s.active_count;
        let s = self.installer.sessions.get_mut(&id).unwrap();
        s.active_count += 1;
        if was == 0 {
            self.host.session_event(SessionEvent::ActiveChanged(id, true));
        }
        Ok(())
    }

    /// `IPackageInstallerSession.close()`.
    pub fn close_session(&mut self, caller: Caller, id: i32) -> PmResult<()> {
        self.owned_session(caller, id)?;
        let s = self.installer.sessions.get_mut(&id).unwrap();
        if s.active_count > 0 {
            s.active_count -= 1;
            if s.active_count == 0 {
                self.host.session_event(SessionEvent::ActiveChanged(id, false));
            }
        }
        Ok(())
    }

    /// `getSessionInfo(sessionId)`.
    pub fn get_session_info(&self, caller: Caller, id: i32) -> Option<SessionInfo> {
        let s = self.session_ref(id)?;
        if s.state == SessionState::Finished {
            return None;
        }
        let ps = s.installer_package_name.as_ref().and_then(|p| self.s.packages.get(p));
        if self.should_filter_application(caller, ps, s.user_id) && !caller.is_system_or_root() && s.installer_uid != caller.uid {
            return None;
        }
        Some(self.info_of(s))
    }

    /// `getAllSessions(userId)`: sessions of the user created by installers visible to the caller.
    pub fn get_all_sessions(&self, caller: Caller, user_id: i32) -> Vec<SessionInfo> {
        self.installer
            .sessions
            .values()
            .filter(|s| s.user_id == user_id && s.state != SessionState::Finished)
            .filter(|s| {
                let ps = s.installer_package_name.as_ref().and_then(|p| self.s.packages.get(p));
                s.installer_uid == caller.uid || !self.should_filter_application(caller, ps, user_id)
            })
            .map(|s| self.info_of(s))
            .collect()
    }

    /// `getMySessions(installerPackageName, userId)`.
    pub fn get_my_sessions(&self, caller: Caller, installer_package_name: &str, user_id: i32) -> PmResult<Vec<SessionInfo>> {
        if !caller.is_system_or_root() && !self.packages_for_uid_internal(caller.uid).iter().any(|p| p == installer_package_name) {
            return Err(PmError::Security(format!("Package {installer_package_name} does not belong to {}", caller.uid)));
        }
        Ok(self.installer.sessions.values().filter(|s| s.user_id == user_id && s.installer_uid == caller.uid && s.state != SessionState::Finished).map(|s| self.info_of(s)).collect())
    }

    // ---- IPackageInstallerSession -----------------------------------------------------------------

    fn assert_writable(&self, caller: Caller, id: i32) -> PmResult<()> {
        let s = self.owned_session(caller, id)?;
        if s.sealed || s.committed {
            return Err(PmError::Security(format!("Session {id} is not open")));
        }
        if s.state == SessionState::Finished {
            return Err(PmError::Security(format!("Session {id} is destroyed")));
        }
        Ok(())
    }

    /// `openWrite(name, offsetBytes, lengthBytes)`: the file to open for writing in the stage dir.
    pub fn open_write(&mut self, caller: Caller, id: i32, name: &str, offset_bytes: i64, length_bytes: i64) -> PmResult<StagedFile> {
        self.assert_writable(caller, id)?;
        if !valid_ext_filename(name) {
            return Err(PmError::IllegalArgument(format!("Invalid name: {name}")));
        }
        let now = self.host.now_ms();
        let s = self.installer.sessions.get_mut(&id).unwrap();
        if !s.names.iter().any(|n| n == name) {
            s.names.push(name.to_string());
        }
        s.updated_ms = now;
        let path = format!("{}/{}", s.stage_dir, name);
        self.write_sessions();
        Ok(StagedFile { path, offset_bytes, length_bytes })
    }

    /// `openRead(name)`.
    pub fn open_read(&self, caller: Caller, id: i32, name: &str) -> PmResult<StagedFile> {
        let s = self.owned_session(caller, id)?;
        if s.state == SessionState::Finished || s.committed {
            return Err(PmError::Security(format!("Session {id} is not open")));
        }
        if !s.names.iter().any(|n| n == name) {
            return Err(PmError::IllegalState(format!("File {name} does not exist in session {id}")));
        }
        Ok(StagedFile { path: format!("{}/{}", s.stage_dir, name), offset_bytes: 0, length_bytes: -1 })
    }

    /// `getNames()`.
    pub fn get_session_names(&self, caller: Caller, id: i32) -> PmResult<Vec<String>> {
        let s = self.owned_session(caller, id)?;
        let mut names: Vec<String> = s.names.clone();
        names.sort();
        Ok(names)
    }

    /// `removeSplit(splitName)`.
    pub fn remove_split(&mut self, caller: Caller, id: i32, split_name: &str) -> PmResult<()> {
        self.assert_writable(caller, id)?;
        let s = self.installer.sessions.get_mut(&id).unwrap();
        if s.params.mode != MODE_INHERIT_EXISTING {
            return Err(PmError::IllegalArgument("Removing splits is only supported in inherit-existing sessions".into()));
        }
        if split_name.is_empty() || !valid_ext_filename(split_name) {
            return Err(PmError::IllegalArgument(format!("Invalid split name: {split_name}")));
        }
        if !s.removed_splits.iter().any(|r| r == split_name) {
            s.removed_splits.push(split_name.to_string());
        }
        self.write_sessions();
        Ok(())
    }

    /// `setClientProgress(progress)`.
    pub fn set_client_progress(&mut self, caller: Caller, id: i32, progress: f32) -> PmResult<()> {
        self.owned_session(caller, id)?;
        let s = self.installer.sessions.get_mut(&id).unwrap();
        s.client_progress = progress.clamp(0.0, 1.0);
        self.publish_progress(id, false);
        Ok(())
    }

    /// `addClientProgress(progress)`.
    pub fn add_client_progress(&mut self, caller: Caller, id: i32, progress: f32) -> PmResult<()> {
        let cur = self.owned_session(caller, id)?.client_progress;
        self.set_client_progress(caller, id, cur + progress)
    }

    /// `seal()`: no more writes; checks the declared files exist.
    pub fn seal(&mut self, caller: Caller, id: i32) -> PmResult<()> {
        self.assert_writable(caller, id)?;
        let s = self.installer.sessions.get_mut(&id).unwrap();
        s.sealed = true;
        Ok(())
    }

    /// `commit(statusReceiver, forTransferred)`.
    pub fn commit_session(&mut self, caller: Caller, id: i32, status_receiver: Option<IntentSenderId>) -> PmResult<()> {
        {
            let s = self.owned_session(caller, id)?;
            if s.committed {
                return Err(PmError::IllegalState("Session has been committed already".into()));
            }
            if s.state == SessionState::Finished {
                return Err(PmError::IllegalState(format!("Session {id} is destroyed")));
            }
        }
        let Some(receiver) = status_receiver else { return Err(PmError::IllegalArgument("statusReceiver must not be null".into())) };
        {
            let s = self.installer.sessions.get_mut(&id).unwrap();
            s.sealed = true;
            s.committed = true;
            s.receiver = Some(receiver);
            s.internal_progress = 0.0;
            s.client_progress = s.client_progress.max(0.0);
        }
        self.host.session_event(SessionEvent::ActiveChanged(id, true));
        self.write_sessions();
        // verification (validateApkInstallLocked)
        let prep = match self.prepare_session(id) {
            Ok(p) => p,
            Err(f) => {
                self.finish_session(id, f.code, Some(f.message), None, false);
                return Ok(());
            }
        };
        // user action?
        match self.user_action_requirement(id, &prep) {
            UserAction::None => {
                self.run_session_install(id, &prep);
            }
            UserAction::Required => {
                let s = self.installer.sessions.get_mut(&id).unwrap();
                s.state = SessionState::PendingUserAction;
                let installer = s.installer_package_name.clone().unwrap_or_default();
                let uid = s.installer_uid;
                let label = s.params.app_label.clone();
                let base_apk = s.resolved_base_path.clone();
                let sender = s.receiver;
                let is_update = self.s.packages.get(&prep.package_name).is_some_and(|p| p.pkg.is_some());
                // STATUS_PENDING_USER_ACTION with the CONFIRM_INSTALL intent
                let confirm = Intent::new(ACTION_CONFIRM_INSTALL).with_package(self.cfg.well_known_packages.get("package_installer").map(|s| s.as_str()).unwrap_or("rubisco.shell"));
                if let Some(sender) = sender {
                    self.host.send_status(sender, &StatusIntent { status: STATUS_PENDING_USER_ACTION, message: None, package_name: None, session_id: id, legacy_status: 0, other_package_name: None, confirm_intent: Some(confirm), pre_approval: false });
                }
                self.host.request_user_confirmation(&ConfirmationRequest { session_id: id, kind: ConfirmationKind::Install { package_name: Some(prep.package_name.clone()), app_label: label, is_update, requester_package: installer, requester_uid: uid, pre_approval: false, apk_path: base_apk } });
                self.host.session_event(SessionEvent::ActiveChanged(id, false));
            }
        }
        Ok(())
    }

    /// `PackageInstallerSession.requestUserPreapproval(details, statusReceiver)`: ask for the user's consent BEFORE the (possibly large) download.
    /// The receiver gets `STATUS_PENDING_USER_ACTION` (with `ACTION_CONFIRM_PRE_APPROVAL`) when the user must answer, then `STATUS_SUCCESS`
    /// (`EXTRA_PRE_APPROVAL` true) once approved, or `STATUS_FAILURE_ABORTED` if refused; when no confirmation is needed, `STATUS_SUCCESS` at once.
    /// An approved session later commits without another prompt (`mPermissionsManuallyAccepted`).
    pub fn request_user_preapproval(&mut self, caller: Caller, id: i32, package_name: Option<String>, label: Option<String>, receiver: IntentSenderId) -> PmResult<()> {
        {
            let s = self.owned_session(caller, id)?;
            if s.params.is_multi_package {
                return Err(PmError::IllegalState(format!("Session {id} is a parent of multi-package session and requestUserPreapproval on the parent session isn't supported.")));
            }
            if s.state == SessionState::Finished {
                return Err(PmError::Security(format!("request of session {id} not allowed after commit")));
            }
            if s.committed {
                return Err(PmError::Security(format!("request of session {id} not allowed after commit")));
            }
            if s.sealed {
                return Err(PmError::Security(format!("request of session {id} not allowed after sealing")));
            }
            if s.preapproval.is_some() {
                return Err(PmError::IllegalState("dispatchPreapprovalRequest not allowed after requesting".into()));
            }
        }
        let s = self.installer.sessions.get_mut(&id).unwrap();
        s.preapproval = Some(Preapproval { package_name: package_name.clone(), label: label.clone(), receiver, pending: false });
        let pkg = package_name.or_else(|| s.params.app_package_name.clone());
        let label = label.or_else(|| s.params.app_label.clone());
        let installer = s.installer_package_name.clone().unwrap_or_default();
        let uid = s.installer_uid;
        self.write_sessions();
        let Some(pkg) = pkg else {
            // nothing to ask about: the package is unknown until the APK is there
            self.send_preapproved(id);
            return Ok(());
        };
        match self.user_action_for(id, &pkg) {
            UserAction::None => self.send_preapproved(id),
            UserAction::Required => {
                if let Some(p) = self.installer.sessions.get_mut(&id).and_then(|s| s.preapproval.as_mut()) {
                    p.pending = true;
                }
                let is_update = self.s.packages.get(&pkg).is_some_and(|p| p.pkg.is_some());
                let confirm = Intent::new(ACTION_CONFIRM_PRE_APPROVAL).with_package(self.cfg.well_known_packages.get("package_installer").map(|s| s.as_str()).unwrap_or("rubisco.shell"));
                self.host.send_status(receiver, &StatusIntent { status: STATUS_PENDING_USER_ACTION, message: None, package_name: None, session_id: id, legacy_status: 0, other_package_name: None, confirm_intent: Some(confirm), pre_approval: true });
                self.host.request_user_confirmation(&ConfirmationRequest { session_id: id, kind: ConfirmationKind::Install { package_name: Some(pkg), app_label: label, is_update, requester_package: installer, requester_uid: uid, pre_approval: true, apk_path: None } });
            }
        }
        Ok(())
    }

    /// `dispatchSessionPreapproved`: `STATUS_SUCCESS` with `EXTRA_PRE_APPROVAL` to the pre-approval receiver.
    fn send_preapproved(&mut self, id: i32) {
        let Some(s) = self.installer.sessions.get(&id) else { return };
        let Some(p) = s.preapproval.as_ref() else { return };
        let r = p.receiver;
        self.host.send_status(r, &StatusIntent { status: STATUS_SUCCESS, message: None, package_name: None, session_id: id, legacy_status: 0, other_package_name: None, confirm_intent: None, pre_approval: true });
    }

    /// `setPermissionsResult(sessionId, accepted)`: the shell's answer to the confirmation (needs
    /// `INSTALL_PACKAGES`: only the system/shell calls this).
    pub fn set_permissions_result(&mut self, caller: Caller, id: i32, accepted: bool) -> PmResult<()> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.INSTALL_PACKAGES") {
            return Err(PmError::Security("setPermissionsResult requires INSTALL_PACKAGES".into()));
        }
        let Some(s) = self.installer.sessions.get(&id) else { return Err(PmError::Security(format!("Caller has no access to session {id}"))) };
        // the answer to a pre-approval request (before the commit): `MSG_PRE_APPROVAL_REQUEST` again, which now finds the user's consent
        if !s.committed && s.preapproval.as_ref().is_some_and(|p| p.pending) {
            if !accepted {
                self.finish_session(id, INSTALL_FAILED_ABORTED, Some("User rejected permissions".into()), None, false);
                return Ok(());
            }
            let s = self.installer.sessions.get_mut(&id).unwrap();
            s.permissions_accepted = true;
            if let Some(p) = s.preapproval.as_mut() {
                p.pending = false;
            }
            self.send_preapproved(id);
            return Ok(());
        }
        if s.state != SessionState::PendingUserAction {
            return Err(PmError::IllegalState(format!("Session {id} is not waiting for the user")));
        }
        if !accepted {
            self.finish_session(id, INSTALL_FAILED_ABORTED, Some("User rejected permissions".into()), None, false);
            return Ok(());
        }
        let s = self.installer.sessions.get_mut(&id).unwrap();
        s.permissions_accepted = true;
        s.state = SessionState::Open;
        let prep = match self.prepare_session(id) {
            Ok(p) => p,
            Err(f) => {
                self.finish_session(id, f.code, Some(f.message), None, false);
                return Ok(());
            }
        };
        self.host.session_event(SessionEvent::ActiveChanged(id, true));
        self.run_session_install(id, &prep);
        Ok(())
    }

    /// Abandon sessions older than [`MAX_AGE_MILLIS`] (`PackageInstallerService.expireSessionsLocked`);
    /// returns the ids removed. The adapter calls this on a timer.
    pub fn expire_sessions(&mut self) -> Vec<i32> {
        let now = self.host.now_ms();
        let old: Vec<i32> = self.installer.sessions.values().filter(|s| s.state != SessionState::Finished && now - s.created_ms >= MAX_AGE_MILLIS).map(|s| s.id).collect();
        for id in &old {
            self.finish_session(*id, INSTALL_FAILED_ABORTED, Some("Session expired".into()), None, false);
        }
        old
    }

    /// Validate the staged files: `PackageInstallerSession.validateApkInstallLocked`. Renames them to their
    /// canonical names (`base.apk`, `split_<name>.apk`) and inherits the existing files for
    /// `MODE_INHERIT_EXISTING`.
    fn prepare_session(&mut self, id: i32) -> Result<PreparedSession, Fail> {
        let s = self.installer.sessions.get(&id).unwrap().clone();
        let stage = s.stage_dir.clone();
        let mut staged: Vec<(String, ApkLite)> = vec![];
        let mut entries = self.host.list_dir(&stage);
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for e in entries {
            // `PackageInstallerSession.sAddedFilter`: every regular file the installer wrote is an APK, whatever it is called
            // (F-Droid writes "PackageInstaller"); only the removal markers and the dex metadata / verity / digest side files are not
            if e.is_dir || is_session_side_file(&e.name) {
                continue;
            }
            let path = format!("{stage}/{}", e.name);
            let lite = self.source.parse_lite(&path, ParseFlags::default()).map_err(Fail::from)?;
            staged.push((path, lite));
        }
        let removed = s.removed_splits.clone();
        if staged.is_empty() && removed.is_empty() {
            return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Session: {id}. No packages staged in {stage}")));
        }
        let existing_name = s.params.app_package_name.clone().or_else(|| staged.first().map(|x| x.1.package_name.clone()));
        let existing = existing_name.as_ref().and_then(|n| self.s.packages.get(&self.resolve_internal_name(n)).cloned()).filter(|p| p.pkg.is_some());
        if s.params.mode == MODE_INHERIT_EXISTING && existing.is_none() {
            return Err(Fail::new(INSTALL_FAILED_INVALID_APK, "Missing existing base package"));
        }
        // consistency within the staged set
        let mut package_name: Option<String> = None;
        let mut version: i64 = 0;
        let mut signing = crate::signing::SigningDetails::unknown();
        let mut seen: Vec<Option<String>> = vec![];
        let mut base: Option<usize> = None;
        for (i, (path, lite)) in staged.iter().enumerate() {
            if seen.contains(&lite.split_name) {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Split {} was defined multiple times", lite.split_name.clone().unwrap_or_else(|| "null".into()))));
            }
            seen.push(lite.split_name.clone());
            if package_name.is_none() {
                package_name = Some(lite.package_name.clone());
                version = lite.version_code;
            }
            if signing.is_unknown() {
                signing = lite.signing.clone();
            }
            let pn = package_name.as_ref().unwrap();
            if *pn != lite.package_name {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{path} package {} inconsistent with {pn}", lite.package_name)));
            }
            if let Some(expected) = &s.params.app_package_name {
                if *expected != lite.package_name {
                    return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{path} specified package {expected} inconsistent with {}", lite.package_name)));
                }
            }
            if version != lite.version_code {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{path} version code {} inconsistent with {version}", lite.version_code)));
            }
            if !signing.signatures_match_exactly(&lite.signing) {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{path} signatures are inconsistent")));
            }
            let target = split_file_name(lite.split_name.as_deref());
            if !valid_ext_filename(&target) {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Invalid filename: {target}")));
            }
            if lite.split_name.is_none() {
                base = Some(i);
            }
        }
        let package_name = match package_name {
            Some(n) => n,
            None => existing_name.clone().ok_or_else(|| Fail::new(INSTALL_FAILED_INVALID_APK, "No package name"))?,
        };
        // canonical file names
        for (path, lite) in &staged {
            let target = format!("{stage}/{}", split_file_name(lite.split_name.as_deref()));
            if *path != target {
                self.host.rename(path, &target).map_err(|e| Fail::new(INSTALL_FAILED_INTERNAL_ERROR, e.message))?;
            }
        }
        if s.params.mode == MODE_FULL_INSTALL {
            if base.is_none() {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, "Full install must include a base package"));
            }
        } else {
            let ex = existing.clone().unwrap();
            let epkg = ex.pkg.clone().unwrap();
            if ex.name != package_name && staged.is_empty() {
                // only removals: take the name from the session
            }
            if !staged.is_empty() && (ex.version_code != version) {
                // inherit requires consistent versions
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Existing package {} version code {} inconsistent with {version}", ex.name, ex.version_code)));
            }
            if !staged.is_empty() && !signing.signatures_match_exactly(&ex.signing) {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, "Existing signatures are inconsistent"));
            }
            for r in &removed {
                if !ex.split_names.contains(r) {
                    return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Split not found: {r}")));
                }
            }
            // inherit the base and the splits that are neither replaced nor removed
            for apk in &epkg.apks {
                let target = format!("{stage}/{}", split_file_name(apk.split_name.as_deref()));
                let replaced = staged.iter().any(|(_, l)| l.split_name == apk.split_name);
                let is_removed = apk.split_name.as_ref().is_some_and(|n| removed.contains(n));
                if !replaced && !is_removed {
                    self.host.copy_file(&apk.path, &target).map_err(|e| Fail::new(if e.code == 0 { INSTALL_FAILED_INTERNAL_ERROR } else { e.code }, e.message))?;
                }
            }
        }
        if let Some(pre) = &s.preapproval {
            // `assertPreapprovalDetailsConsistentIfNeededLocked`: the APK must be the app the user approved
            if let Some(want) = &pre.package_name {
                if *want != package_name {
                    return Err(Fail::new(INSTALL_FAILED_INTERNAL_ERROR, format!("PreapprovalDetails inconsistent with {package_name}: approved {want}")));
                }
            }
        }
        let base_path = format!("{stage}/base.apk");
        self.installer.sessions.get_mut(&id).unwrap().resolved_base_path = Some(base_path);
        Ok(PreparedSession { package_name, version_code: version })
    }

    /// `computeUserActionRequirement`.
    fn user_action_requirement(&mut self, id: i32, prep: &PreparedSession) -> UserAction {
        self.user_action_for(id, &prep.package_name)
    }

    /// The configured "the user has said yes to everything" policy (`Config::auto_confirm_user_actions`) on top of [`Self::user_action_for_inner`].
    fn user_action_for(&mut self, id: i32, package_name: &str) -> UserAction {
        match self.user_action_for_inner(id, package_name) {
            UserAction::Required if self.cfg.auto_confirm_user_actions => {
                self.warn(format!("session {id}: user confirmation for {package_name} assumed (auto-confirm)"));
                UserAction::None
            }
            a => a,
        }
    }

    fn user_action_for_inner(&mut self, id: i32, package_name: &str) -> UserAction {
        let prep = PreparedSession { package_name: package_name.to_string(), version_code: 0 };
        let prep = &prep;
        let s = self.installer.sessions.get(&id).unwrap().clone();
        if s.permissions_accepted {
            return UserAction::None;
        }
        let force = s.params.install_flags & INSTALL_FORCE_PERMISSION_PROMPT != 0 || s.params.require_user_action == USER_ACTION_REQUIRED;
        let typical = if force { UserAction::Required } else { UserAction::None };
        let uid = s.installer_uid;
        let caller = Caller::new(uid);
        if caller.is_system_or_root() {
            return typical;
        }
        let existing = self.s.packages.get(&prep.package_name).filter(|p| p.pkg.is_some());
        let is_update = existing.is_some();
        let has = |perm: &str| self.host.check_uid_permission(uid, perm);
        let is_self_update = existing.is_some_and(|p| p.app_id == app_id(uid));
        let perm_granted = has("android.permission.INSTALL_PACKAGES") || (has("android.permission.INSTALL_PACKAGE_UPDATES") && is_update) || (has("android.permission.INSTALL_SELF_UPDATES") && is_self_update);
        if perm_granted || caller.app_id() == SHELL_UID {
            return typical;
        }
        let is_installer_of_record = existing.is_some_and(|p| p.install_source.installer_package_name == s.installer_package_name);
        if s.params.require_user_action == USER_ACTION_NOT_REQUIRED && has("android.permission.UPDATE_PACKAGES_WITHOUT_USER_ACTION") && (is_installer_of_record || is_self_update) {
            // silent update: only for targetSdk >= S, throttled
            let target_ok = existing.is_some_and(|p| p.target_sdk_version >= 31);
            let key = (s.installer_package_name.clone().unwrap_or_default(), prep.package_name.clone());
            let now = self.host.now_ms();
            let last = self.installer.silent_updates.get(&key).copied();
            if target_ok && last.is_none_or(|l| now - l >= SILENT_UPDATE_THROTTLE_MS) {
                self.installer.silent_updates.insert(key, now);
                return UserAction::None;
            }
        }
        UserAction::Required
    }

    fn run_session_install(&mut self, id: i32, prep: &PreparedSession) {
        let s = self.installer.sessions.get(&id).unwrap().clone();
        let mut p = InstallParams::new(&s.stage_dir);
        p.installer_package_name = s.installer_package_name.clone();
        p.installer_uid = s.installer_uid;
        p.install_flags = s.params.install_flags;
        p.user_id = if s.params.install_flags & INSTALL_ALL_USERS != 0 { USER_ALL } else { s.user_id };
        p.install_reason = s.params.install_reason;
        p.initiating_package_name = s.installer_package_name.clone();
        p.originating_package_name = None;
        p.package_source = s.params.package_source;
        p.abi_override = s.params.abi_override.clone();
        p.volume_uuid = s.params.volume_uuid.clone();
        p.required_installed_version_code = s.params.required_installed_version_code;
        p.whitelisted_restricted_permissions = s.params.whitelisted_restricted_permissions.clone();
        p.request_update_ownership = s.params.install_flags & INSTALL_REQUEST_UPDATE_OWNERSHIP != 0;
        p.app_package_name = s.params.app_package_name.clone().or(Some(prep.package_name.clone()));
        // INSTALL_ALL_USERS is not honoured for ordinary installers (masked at creation); system sessions may
        if s.user_id == USER_ALL {
            p.user_id = USER_ALL;
        }
        self.installer.sessions.get_mut(&id).unwrap().internal_progress = 0.5;
        self.publish_progress(id, false);
        let res = self.install_package(&p);
        self.finish_session(id, res.return_code, res.message.clone(), res.package_name.clone().or(Some(prep.package_name.clone())), res.is_update);
    }

    /// `dispatchSessionFinished` + status delivery + staging cleanup.
    pub(crate) fn finish_session(&mut self, id: i32, code: i32, message: Option<String>, package: Option<String>, is_update: bool) {
        let Some(s) = self.installer.sessions.get_mut(&id) else { return };
        if s.state == SessionState::Finished {
            return;
        }
        let success = code == INSTALL_SUCCEEDED;
        if success {
            s.internal_progress = 1.0;
            s.client_progress = 1.0;
        }
        s.state = SessionState::Finished;
        s.result = Some((code, message.clone()));
        // a session that dies before its commit (pre-approval refused, expired, abandoned) answers the pre-approval receiver
        // (`sendUpdateToRemoteStatusReceiver(.., forPreapproval = isPreapprovalRequested() && !isCommitted())`)
        let pre_approval = s.preapproval.is_some() && !s.committed;
        let receiver = if pre_approval { s.preapproval.as_ref().map(|p| p.receiver) } else { s.receiver };
        let (stage, session_pkg) = (s.stage_dir.clone(), s.params.app_package_name.clone());
        let was_active = s.active_count > 0 || s.committed;
        s.active_count = 0;
        if success {
            self.publish_progress(id, true);
        }
        if let Some(r) = receiver {
            let st = StatusIntent {
                status: install_status_to_public_status(code),
                message: Some(install_status_to_string(code, message.as_deref())),
                package_name: package.clone().or(session_pkg),
                session_id: id,
                legacy_status: code,
                other_package_name: None,
                confirm_intent: None,
                pre_approval,
            };
            let _ = is_update;
            self.host.send_status(r, &st);
        }
        if was_active {
            self.host.session_event(SessionEvent::ActiveChanged(id, false));
        }
        self.host.session_event(SessionEvent::Finished(id, success));
        // the stage dir is consumed by a successful install (renamed); remove leftovers otherwise
        if !success {
            let _ = self.host.remove_all(&stage);
        }
        self.installer.sessions.remove(&id);
        self.write_sessions();
    }

    // ---- uninstall / install existing through the installer ----------------------------------------

    /// `PackageInstaller.uninstall(versionedPackage, callerPackageName, flags, statusReceiver, userId)`.
    pub fn uninstall(&mut self, caller: Caller, package: &str, version_code: i64, caller_package: &str, flags: i32, status_receiver: Option<IntentSenderId>, user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root_or_shell() && !self.packages_for_uid_internal(caller.uid).iter().any(|p| p == caller_package) {
            return Err(PmError::Security(format!("Package {caller_package} does not belong to {}", caller.uid)));
        }
        if caller.is_system_or_root_or_shell() || self.host.check_uid_permission(caller.uid, "android.permission.DELETE_PACKAGES") {
            let r = self.delete_package(if caller.is_system_or_root_or_shell() { caller } else { Caller::system() }, package, version_code, user_id, flags);
            self.send_delete_status(status_receiver, package, r.code, r.message);
            return Ok(());
        }
        // an installer of record may not silently uninstall: confirm with the user
        let target_sdk = self.s.packages.get(caller_package).map(|p| p.target_sdk_version).unwrap_or(0);
        if target_sdk >= 28 && !self.host.check_uid_permission(caller.uid, "android.permission.REQUEST_DELETE_PACKAGES") {
            return Err(PmError::Security(format!("Neither user {} nor current process has android.permission.REQUEST_DELETE_PACKAGES.", caller.uid)));
        }
        if self.cfg.auto_confirm_user_actions {
            self.warn(format!("uninstall of {package} by {caller_package}: user confirmation assumed (auto-confirm)"));
            let r = self.delete_package(Caller::system(), package, version_code, user_id, flags);
            self.send_delete_status(status_receiver, package, r.code, r.message);
            return Ok(());
        }
        self.installer.next_uninstall_token += 1;
        let token = -self.installer.next_uninstall_token;
        self.pending_uninstalls.insert(token, PendingUninstall { package: package.to_string(), version_code, user_id, flags, sender: status_receiver, caller_package: caller_package.to_string(), caller: (caller.uid, caller.pid) });
        if let Some(r) = status_receiver {
            let intent = Intent::new("android.intent.action.UNINSTALL_PACKAGE").with_data(&format!("package:{package}"));
            self.host.send_status(r, &StatusIntent { status: STATUS_PENDING_USER_ACTION, message: None, package_name: Some(package.to_string()), session_id: token, legacy_status: 0, other_package_name: None, confirm_intent: Some(intent), pre_approval: false });
        }
        self.host.request_user_confirmation(&ConfirmationRequest { session_id: token, kind: ConfirmationKind::Uninstall { package_name: package.to_string(), requester_package: caller_package.to_string(), all_users: flags & DELETE_ALL_USERS != 0 } });
        Ok(())
    }

    /// The shell's answer to an uninstall confirmation (`token` = the id given in the confirmation request).
    pub fn confirm_uninstall(&mut self, caller: Caller, token: i32, accepted: bool) -> PmResult<()> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("confirmUninstall requires a system caller".into()));
        }
        let Some(p) = self.pending_uninstalls.remove(&token) else { return Err(PmError::IllegalState(format!("No pending uninstall {token}"))) };
        if !accepted {
            self.send_delete_status(p.sender, &p.package, DELETE_FAILED_ABORTED, Some("User declined".to_string()));
            return Ok(());
        }
        let r = self.delete_package(Caller::system(), &p.package, p.version_code, p.user_id, p.flags);
        self.send_delete_status(p.sender, &p.package, r.code, r.message);
        Ok(())
    }

    fn send_delete_status(&mut self, sender: Option<IntentSenderId>, package: &str, code: i32, msg: Option<String>) {
        if let Some(r) = sender {
            self.host.send_status(r, &StatusIntent { status: delete_status_to_public_status(code), message: Some(delete_status_to_string(code, msg.as_deref())), package_name: Some(package.to_string()), session_id: INVALID_ID, legacy_status: code, other_package_name: None, confirm_intent: None, pre_approval: false });
        }
    }

    /// `uninstallExistingPackage(versionedPackage, callerPackageName, statusReceiver, userId)`.
    pub fn uninstall_existing_package(&mut self, caller: Caller, package: &str, status_receiver: Option<IntentSenderId>, user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root_or_shell() && !self.host.check_uid_permission(caller.uid, "android.permission.DELETE_PACKAGES") {
            return Err(PmError::Security("uninstallExistingPackage requires DELETE_PACKAGES".into()));
        }
        let r = self.delete_existing_package(Caller::system(), package, user_id);
        self.send_delete_status(status_receiver, package, r.code, r.message);
        Ok(())
    }

    /// `installExistingPackage(packageName, installFlags, installReason, statusReceiver, userId, ...)`.
    pub fn installer_install_existing_package(&mut self, caller: Caller, package: &str, install_flags: i32, install_reason: i32, status_receiver: Option<IntentSenderId>, user_id: i32) {
        let code = self.install_existing_package(caller, package, user_id, install_flags, install_reason);
        if let Some(r) = status_receiver {
            self.host.send_status(r, &StatusIntent { status: install_status_to_public_status(code), message: Some(install_status_to_string(code, None)), package_name: Some(package.to_string()), session_id: INVALID_ID, legacy_status: code, other_package_name: None, confirm_intent: None, pre_approval: false });
        }
    }
}

#[derive(Debug, Clone)]
struct PreparedSession {
    package_name: String,
    #[allow(dead_code)]
    version_code: i64,
}

enum UserAction {
    None,
    Required,
}

impl SessionParams {
    /// `forceQueryableOverride` may only be set by root/shell.
    fn forced_queryable_check(&self, caller: Caller) -> bool {
        self.force_queryable_override && !matches!(caller.app_id(), ROOT_UID | SHELL_UID)
    }
}
