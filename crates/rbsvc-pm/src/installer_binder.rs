//! `android.content.pm.IPackageInstaller` and the per-session `IPackageInstallerSession` binders.
//!
//! * [`installer_binder`]: the singleton returned by `IPackageManager.getPackageInstaller()`.
//! * Sessions: `openSession(id)` returns a new `IPackageInstallerSession` binder bound to that id; the file methods
//!   (`openWrite`, `write`, `openRead`) hand out descriptors on the files of the stage directory
//!   (`PackageInstallerSession.doWriteInternal` / `openReadInternal`: `O_CREAT|O_WRONLY` mode 0644, then `lseek(offset)`).
//! * Status receivers: the `IntentSender` argument of `commit` / `uninstall` / `installExistingPackage` is registered in the host
//!   (`IntentSenderId`) and fired as `IIntentSender.send(fillIn)` when the core reports the status
//!   ([`crate::sender`]); the entry is released with the final status.
//! * Callbacks (`registerCallback`): [`Shared::register_callback`]; the core's `SessionEvent`s become the five
//!   `IPackageInstallerCallback` oneway calls.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::sync::Arc;

use rbbinder::{Parcel, Result, SpIBinder, Status};

use rbabi_app::VersionedPackage;
use rbabi_intent::{ComponentName, IntentSender};
use rbabi_pm::util::classes;
use rbabi_pm::{SessionInfo, SessionParams};
use rbifaces::r#gen::android::content::pm::i_package_installer::{DESCRIPTOR, IPackageInstaller, PackageInstallerStub, transactions as t};
use rbifaces::r#gen::android::content::pm::i_package_installer_session::{DESCRIPTOR as SESSION_DESCRIPTOR, IPackageInstallerSession, PackageInstallerSessionStub, transactions as st};
use rbpm::host::IntentSenderId;
use rbpm::pm::Caller;

use crate::convert::*;
use crate::intercept::*;
use crate::service::{Shared, pm_err};

/// The `IPackageInstaller` binder (one per service, created on first use).
pub fn installer_binder(sh: &Arc<Shared>) -> SpIBinder {
    sh.installer_binder
        .get_or_init(|| {
            let mut ic = Intercept::new(DESCRIPTOR, Arc::new(PackageInstallerStub::new(InstallerBinder { sh: sh.clone() })));
            install_installer_handlers(&mut ic, sh);
            ic.into_binder()
        })
        .clone()
}

pub fn installer_handled_codes(sh: &Arc<Shared>) -> Vec<u32> {
    let mut ic = Intercept::new(DESCRIPTOR, Arc::new(PackageInstallerStub::new(InstallerBinder { sh: sh.clone() })));
    install_installer_handlers(&mut ic, sh);
    ic.codes()
}

pub fn session_handled_codes(sh: &Arc<Shared>) -> Vec<u32> {
    let mut ic = Intercept::new(SESSION_DESCRIPTOR, Arc::new(PackageInstallerSessionStub::new(SessionBinder { sh: sh.clone(), id: 0 })));
    install_session_handlers(&mut ic, sh, 0);
    ic.codes()
}

fn sender_id(sh: &Shared, s: &IntentSender) -> Option<IntentSenderId> {
    s.binder.clone().map(|b| sh.state.register_sender(b))
}

pub struct InstallerBinder {
    sh: Arc<Shared>,
}

impl InstallerBinder {
    fn c(&self) -> Caller {
        self.sh.caller()
    }
    fn u(&self, c: Caller, user_id: i32, name: &str) -> Result<i32> {
        self.sh.resolve_user(c, user_id, true, true, name)
    }
}

impl IPackageInstaller for InstallerBinder {
    fn update_session_app_label(&self, session_id: i32, app_label: &str) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.update_session_app_label(c, session_id, app_label)).map_err(pm_err)
    }
    fn abandon_session(&self, session_id: i32) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.abandon_session(c, session_id)).map_err(pm_err)
    }
    fn open_session(&self, session_id: i32) -> Result<SpIBinder> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.open_session(c, session_id)).map_err(pm_err)?;
        Ok(session_binder(&self.sh, session_id))
    }
    fn register_callback(&self, callback: &SpIBinder, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "registerCallback")?;
        self.sh.register_callback(callback, u);
        Ok(())
    }
    fn unregister_callback(&self, callback: &SpIBinder) -> Result<()> {
        self.sh.unregister_callback(callback);
        Ok(())
    }
    fn uninstall(&self, versioned_package: &VersionedPackage, caller_package_name: &str, flags: i32, status_receiver: &IntentSender, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "uninstall")?;
        let id = sender_id(&self.sh, status_receiver);
        let pkg = versioned_package.package_name.clone().unwrap_or_default();
        let r = self.sh.with_pm(|pm| pm.uninstall(c, &pkg, versioned_package.version_code, caller_package_name, flags, id, u));
        if r.is_err() {
            if let Some(id) = id {
                self.sh.state.release_sender(id);
            }
        }
        r.map_err(pm_err)
    }
    fn uninstall_existing_package(&self, versioned_package: &VersionedPackage, _caller_package_name: &str, status_receiver: &IntentSender, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "uninstallExistingPackage")?;
        let id = sender_id(&self.sh, status_receiver);
        let pkg = versioned_package.package_name.clone().unwrap_or_default();
        let r = self.sh.with_pm(|pm| pm.uninstall_existing_package(c, &pkg, id, u));
        if r.is_err() {
            if let Some(id) = id {
                self.sh.state.release_sender(id);
            }
        }
        r.map_err(pm_err)
    }
    fn install_existing_package(&self, package_name: &str, install_flags: i32, install_reason: i32, status_receiver: &IntentSender, user_id: i32, _white_listed_permissions: &[String]) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "installExistingPackage")?;
        let id = sender_id(&self.sh, status_receiver);
        self.sh.with_pm(|pm| pm.installer_install_existing_package(c, package_name, install_flags, install_reason, id, u));
        Ok(())
    }
    fn set_permissions_result(&self, session_id: i32, accepted: bool) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_permissions_result(c, session_id, accepted)).map_err(pm_err)
    }
    fn bypass_next_staged_installer_check(&self, _value: bool) -> Result<()> {
        Ok(())
    }
    fn bypass_next_allowed_apex_update_check(&self, _value: bool) -> Result<()> {
        Ok(())
    }
    fn disable_verification_for_uid(&self, _uid: i32) -> Result<()> {
        Ok(())
    }
}

fn install_installer_handlers(ic: &mut Intercept, sh: &Arc<Shared>) {
    let s = sh.clone();
    ic.handle(t::CREATE_SESSION, move |d: &mut Parcel| {
        let c = s.caller();
        let params: SessionParams = d.a_parcelable().map_err(|e| match e {
            Status::Exception { code, message } if code == rbbinder::status::EX_BAD_PARCELABLE => {
                Status::illegal_argument(format!("unsupported SessionParams (an app icon or data loader?): {message}"))
            }
            other => other,
        })?;
        let (installer, _tag, user) = (d.a_nstr()?, d.a_nstr()?, d.a_i32()?);
        let u = s.resolve_user(c, user, true, true, "createSession")?;
        let core = session_params_from_wire(&params);
        s.with_pm(|pm| pm.create_session(c, core, installer.as_deref(), u)).map_err(pm_err)
    });
    let s = sh.clone();
    // the icon is a Bitmap we cannot decode and do not need: only the id is read
    ic.handle(t::UPDATE_SESSION_APP_ICON, move |d: &mut Parcel| {
        let c = s.caller();
        let id = d.a_i32()?;
        s.with_pm(|pm| pm.update_session_app_icon(c, id)).map_err(pm_err)
    });
    let s = sh.clone();
    ic.handle(t::GET_SESSION_INFO, move |d: &mut Parcel| {
        let c = s.caller();
        let id = d.a_i32()?;
        Ok(Typed::<SessionInfo>(s.with_pm(|pm| pm.get_session_info(c, id)).as_ref().map(session_info)))
    });
    let s = sh.clone();
    ic.handle(t::GET_ALL_SESSIONS, move |d: &mut Parcel| {
        let c = s.caller();
        let user = d.a_i32()?;
        let u = s.resolve_user(c, user, true, true, "getAllSessions")?;
        let list = s.with_pm(|pm| pm.get_all_sessions(c, u));
        Ok(Slice::<SessionInfo> { class: classes::SESSION_INFO, items: list.iter().map(session_info).collect() })
    });
    let s = sh.clone();
    ic.handle(t::GET_MY_SESSIONS, move |d: &mut Parcel| {
        let c = s.caller();
        let (installer, user) = (d.a_str()?, d.a_i32()?);
        let u = s.resolve_user(c, user, true, true, "getMySessions")?;
        let list = s.with_pm(|pm| pm.get_my_sessions(c, &installer, u)).map_err(pm_err)?;
        Ok(Slice::<SessionInfo> { class: classes::SESSION_INFO, items: list.iter().map(session_info).collect() })
    });
    ic.handle(t::GET_STAGED_SESSIONS, |_d: &mut Parcel| Ok(Slice::<SessionInfo> { class: classes::SESSION_INFO, items: vec![] }));
    ic.handle(t::GET_DEVELOPER_VERIFICATION_SERVICE_PROVIDER, |_d: &mut Parcel| Ok(Typed::<ComponentName>(None)));
    ic.handle(t::GET_DEVELOPER_VERIFICATION_POLICY_DELEGATE_PACKAGE, |_d: &mut Parcel| Ok(None::<String>));
}

// ---- sessions ---------------------------------------------------------------------------------------------------------

pub fn session_binder(sh: &Arc<Shared>, id: i32) -> SpIBinder {
    let mut ic = Intercept::new(SESSION_DESCRIPTOR, Arc::new(PackageInstallerSessionStub::new(SessionBinder { sh: sh.clone(), id })));
    install_session_handlers(&mut ic, sh, id);
    ic.into_binder()
}

fn install_session_handlers(ic: &mut Intercept, sh: &Arc<Shared>, id: i32) {
    // `getPreVerifiedDomains` (set_pre_verified_domains flag): null
    ic.handle(st::GET_PRE_VERIFIED_DOMAINS, |_d: &mut Parcel| Ok(Typed::<ComponentName>(None)));
    // `requestUserPreapproval(in PreapprovalDetails details, in IntentSender statusReceiver)` (PreapprovalDetails has no generated mapping)
    let s = sh.clone();
    ic.handle(st::REQUEST_USER_PREAPPROVAL, move |d: &mut Parcel| {
        let c = s.caller();
        let (package, label) = read_preapproval_details(d)?;
        let sender: IntentSender = d.a_parcelable()?;
        let Some(sid) = sender_id(&s, &sender) else { return Err(Status::illegal_argument("Status receiver cannot be null.".to_string())) };
        let r = s.with_pm(|pm| pm.request_user_preapproval(c, id, package, label, sid));
        if r.is_err() {
            s.state.release_sender(sid);
        }
        r.map_err(pm_err)
    });
}

/// `PreapprovalDetails.writeToParcel`: `byte flags (1 = icon)`, the icon `Bitmap` if any, `CharSequence label` (`int kind` + `String8`), `String8 locale`,
/// `String8 packageName`, after the `int` of a non-null `in` parcelable. The Bitmap's blob (in place or an ashmem fd) is the graphics library's
/// layout and not needed here: with an icon the label and package come from the session's own parameters, and the `IntentSender` that follows is the
/// last binder object of the parcel (`Parcel::last_object_offset`).
fn read_preapproval_details(d: &mut Parcel) -> std::result::Result<(Option<String>, Option<String>), Status> {
    if d.a_i32()? == 0 {
        return Err(Status::null_pointer("preapprovalDetails cannot be null."));
    }
    let flags = d.read_i8().map_err(|e| Status::Transport(e))? as u8;
    if flags & 1 != 0 {
        let off = d.last_object_offset().ok_or_else(|| Status::illegal_argument("PreapprovalDetails: icon without a status receiver".to_string()))?;
        // the IntentSender is a typed object: `int 1` + the binder
        let end = off.saturating_sub(4);
        let (package, label) = tail_package_and_label(d.data(), end);
        d.set_data_position(end).map_err(|e| Status::Transport(e))?;
        return Ok((package, label));
    }
    let kind = d.a_i32()?;
    let label = d.read_string8().map_err(|e| Status::Transport(e))?;
    if kind != 1 {
        // a `Spanned` label: styles follow; the same trick
        let off = d.last_object_offset().ok_or_else(|| Status::illegal_argument("PreapprovalDetails: no status receiver".to_string()))?;
        d.set_data_position(off.saturating_sub(4)).map_err(|e| Status::Transport(e))?;
        return Ok((None, label));
    }
    let _locale = d.read_string8().map_err(|e| Status::Transport(e))?;
    let package = d.read_string8().map_err(|e| Status::Transport(e))?;
    Ok((package, label))
}

/// The `String8` that ends exactly at `end` (`int len`, bytes, NUL, padding to 4; a null one is `int -1`): `(start, value)`. Searches backwards, since
/// the layout in front of it (a `Bitmap`) is not parsed. `ok` accepts the candidate text.
fn string8_ending_at(data: &[u8], end: usize, floor: usize, ok: impl Fn(&str) -> bool) -> Option<(usize, Option<String>)> {
    let i32_at = |p: usize| data.get(p..p + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if end >= 4 && i32_at(end - 4) == Some(-1) {
        return Some((end - 4, None));
    }
    let mut start = end.checked_sub(8)?;
    loop {
        if let Some(len) = i32_at(start).filter(|l| *l >= 0) {
            let len = len as usize;
            if start + 4 + (len + 1).div_ceil(4) * 4 == end && data.get(start + 4 + len) == Some(&0) {
                if let Ok(t) = std::str::from_utf8(&data[start + 4..start + 4 + len]) {
                    if ok(t) {
                        return Some((start, Some(t.to_string())));
                    }
                }
            }
        }
        if start < floor + 4 {
            return None;
        }
        start -= 4;
    }
}

/// `PreapprovalDetails` with an icon: the `Bitmap` in front is skipped, and `label`, `locale`, `packageName` are read backwards from the `IntentSender`
/// (`end` = where its `int 1` starts). `(package, label)`; `None` where the layout is not recognised.
fn tail_package_and_label(data: &[u8], end: usize) -> (Option<String>, Option<String>) {
    let floor = end.saturating_sub(4096);
    let ident = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_');
    let Some((pstart, package)) = string8_ending_at(data, end, floor, ident) else { return (None, None) };
    let Some((lstart, _locale)) = string8_ending_at(data, pstart, floor, |t| t.len() <= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')) else { return (package, None) };
    // the label is a `CharSequence`: `int kind (1 = String)` in front of its text
    let i32_at = |p: usize| data.get(p..p + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let mut c = lstart.saturating_sub(8);
    while c > floor + 4 {
        if i32_at(c - 4) == Some(1) {
            if let Some(len) = i32_at(c).filter(|l| *l > 0).map(|l| l as usize) {
                if c + 4 + (len + 1).div_ceil(4) * 4 == lstart && data.get(c + 4 + len) == Some(&0) {
                    if let Ok(t) = std::str::from_utf8(&data[c + 4..c + 4 + len]) {
                        return (package, Some(t.to_string()));
                    }
                }
            }
        }
        c -= 4;
    }
    (package, None)
}

pub struct SessionBinder {
    sh: Arc<Shared>,
    id: i32,
}

impl SessionBinder {
    fn c(&self) -> Caller {
        self.sh.caller()
    }

    fn write_target(&self, name: &str, offset: i64, length: i64) -> Result<std::fs::File> {
        let c = self.c();
        let f = self.sh.with_pm(|pm| pm.open_write(c, self.id, name, offset, length)).map_err(pm_err)?;
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false) // `O_CREAT|O_WRONLY`: an app may re-open a file to patch it
            .mode(0o644)
            .open(&f.path)
            .map_err(|e| Status::illegal_state(format!("failed to open {} for writing: {e}", f.path)))?;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o644));
        if offset > 0 {
            let mut file2 = &file;
            file2.seek(SeekFrom::Start(offset as u64)).map_err(|e| Status::illegal_state(format!("lseek: {e}")))?;
        }
        if length > 0 {
            // posix_fallocate(fd, offset, length): reserve the space (ENOSPC is an exception in Android)
            use std::os::fd::AsRawFd;
            // SAFETY: a plain syscall on a descriptor we own.
            let r = unsafe { libc::posix_fallocate(file.as_raw_fd(), offset.max(0), length) };
            if r == libc::ENOSPC {
                return Err(Status::illegal_state("no space left on the device".to_string()));
            }
        }
        Ok(file)
    }
}

impl IPackageInstallerSession for SessionBinder {
    fn set_client_progress(&self, progress: f32) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_client_progress(c, self.id, progress)).map_err(pm_err)
    }
    fn add_client_progress(&self, progress: f32) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.add_client_progress(c, self.id, progress)).map_err(pm_err)
    }
    fn get_names(&self) -> Result<Vec<String>> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.get_session_names(c, self.id)).map_err(pm_err)
    }
    fn open_write(&self, name: &str, offset_bytes: i64, length_bytes: i64) -> Result<OwnedFd> {
        // the framework's default (`fw.revocable_fd` false): the app wraps what we return in FileBridge.FileBridgeOutputStream
        let file = self.write_target(name, offset_bytes, length_bytes)?;
        crate::bridge::serve(file).map_err(|e| Status::illegal_state(format!("failed to open the bridge: {e}")))
    }
    fn open_read(&self, name: &str) -> Result<OwnedFd> {
        let c = self.c();
        let f = self.sh.with_pm(|pm| pm.open_read(c, self.id, name)).map_err(pm_err)?;
        let file = std::fs::File::open(&f.path).map_err(|e| Status::illegal_state(format!("failed to open {}: {e}", f.path)))?;
        Ok(OwnedFd::from(file))
    }
    /// `write(name, offset, length, fd)`: copies `length` bytes (or to EOF for -1) of `fd` into the stage file.
    fn write(&self, name: &str, offset_bytes: i64, length_bytes: i64, fd: &OwnedFd) -> Result<()> {
        let mut dst = self.write_target(name, offset_bytes, length_bytes)?;
        let src_fd = fd.try_clone().map_err(|e| Status::illegal_state(format!("dup: {e}")))?;
        let mut src = std::fs::File::from(src_fd);
        let copied = if length_bytes >= 0 { std::io::copy(&mut (&mut src).take(length_bytes as u64), &mut dst) } else { std::io::copy(&mut src, &mut dst) };
        copied.map_err(|e| Status::illegal_state(format!("write failed: {e}")))?;
        Ok(())
    }
    fn remove_split(&self, split_name: &str) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.remove_split(c, self.id, split_name)).map_err(pm_err)
    }
    /// `close()` is legal after the session finished (`commit` of a silent install destroys it before the app closes it).
    fn close(&self) -> Result<()> {
        let c = self.c();
        match self.sh.with_pm(|pm| pm.close_session(c, self.id)) {
            Err(_) if self.sh.with_pm(|pm| pm.get_session_info(Caller::system(), self.id)).is_none() => Ok(()),
            r => r.map_err(pm_err),
        }
    }
    fn commit(&self, status_receiver: &IntentSender, _for_transferred: bool) -> Result<()> {
        let c = self.c();
        let id = sender_id(&self.sh, status_receiver);
        let r = self.sh.with_pm(|pm| pm.commit_session(c, self.id, id));
        if r.is_err() {
            if let Some(id) = id {
                self.sh.state.release_sender(id);
            }
        }
        r.map_err(pm_err)
    }
    fn abandon(&self) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.abandon_session(c, self.id)).map_err(pm_err)
    }
    fn seal(&self) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.seal(c, self.id)).map_err(pm_err)
    }
    fn fetch_package_names(&self) -> Result<Vec<String>> {
        let c = self.c();
        let info = self.sh.with_pm(|pm| pm.get_session_info(c, self.id));
        Ok(info.and_then(|i| i.app_package_name).into_iter().collect())
    }
    fn is_multi_package(&self) -> Result<bool> {
        Ok(false)
    }
    fn get_child_session_ids(&self) -> Result<Vec<i32>> {
        Ok(vec![])
    }
    fn get_parent_session_id(&self) -> Result<i32> {
        Ok(-1)
    }
    fn is_staged(&self) -> Result<bool> {
        Ok(false)
    }
    fn get_install_flags(&self) -> Result<i32> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.get_session_info(c, self.id)).map(|i| i.install_flags).unwrap_or(0))
    }
    fn is_application_enabled_setting_persistent(&self) -> Result<bool> {
        Ok(false)
    }
    fn is_request_update_ownership(&self) -> Result<bool> {
        let c = self.c();
        let flags = self.sh.with_pm(|pm| pm.get_session_info(c, self.id)).map(|i| i.install_flags).unwrap_or(0);
        Ok(flags & rbpm::consts::INSTALL_REQUEST_UPDATE_OWNERSHIP != 0)
    }
}

#[cfg(test)]
mod preapproval_tests {
    use super::tail_package_and_label;

    fn s8(t: &str) -> Vec<u8> {
        let mut v = (t.len() as i32).to_le_bytes().to_vec();
        v.extend(t.as_bytes());
        v.push(0);
        while v.len() % 4 != 0 {
            v.push(0);
        }
        v
    }

    #[test]
    fn label_and_package_are_found_behind_an_unparsed_bitmap() {
        for label in ["Nightjar", "Bag: Bitcoin Portfolio", "A", "Ünïcode app"] {
            let mut d = vec![0xAB; 1000 + 4]; // the Bitmap: noise, 4-aligned
            d.extend(1i32.to_le_bytes());
            d.extend(s8(label));
            d.extend(s8("en_US"));
            d.extend(s8("com.example.nightjar"));
            let end = d.len();
            d.extend(1i32.to_le_bytes()); // the IntentSender follows
            d.extend([0u8; 24]);
            assert_eq!(tail_package_and_label(&d, end), (Some("com.example.nightjar".to_string()), Some(label.to_string())), "{label}");
        }
        // a null locale
        let mut d = vec![0x11; 400];
        d.extend(1i32.to_le_bytes());
        d.extend(s8("Nightjar"));
        d.extend((-1i32).to_le_bytes());
        d.extend(s8("com.a.b"));
        let end = d.len();
        assert_eq!(tail_package_and_label(&d, end), (Some("com.a.b".to_string()), Some("Nightjar".to_string())));
    }
}
