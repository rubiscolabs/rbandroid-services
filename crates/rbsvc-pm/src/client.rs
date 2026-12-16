//! A small typed client of the `package` service over a binder (what an app's `ApplicationPackageManager` /
//! `PackageInstaller` do), built from the generated proxies where they exist and hand written requests for the
//! methods `rbifaces` cannot generate. It decodes with `rbabi-pm`, so it checks both directions of the wire.
//! Used by the tests, by the `rbpm-install` CLI and as living documentation of the calls.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rbbinder::status::*;
use rbbinder::{FLAG_ONEWAY, Parcel, Parcelable, Remotable, SpIBinder, Status, StatusT};

use rbabi_app::{ActivityInfo, ApplicationInfo, VersionedPackage};
use rbabi_intent::{ComponentName, Intent, IntentSender};
use rbabi_pm::util::classes;
use rbabi_pm::{InstallSourceInfo, PackageInfo, ResolveInfo, SessionInfo, SessionParams};
use rbifaces::r#gen::android::content::pm::i_package_installer::{IPackageInstaller, PackageInstallerProxy};
use rbifaces::r#gen::android::content::pm::i_package_installer_session::{IPackageInstallerSession, PackageInstallerSessionProxy};
use rbifaces::r#gen::android::content::pm::i_package_manager::{DESCRIPTOR as PM, transactions as t};

use crate::sender::{EXTRA_LEGACY_STATUS, EXTRA_PACKAGE_NAME, EXTRA_SESSION_ID, EXTRA_STATUS, EXTRA_STATUS_MESSAGE, IIINTENT_SENDER_DESCRIPTOR};

type R<T> = std::result::Result<T, Status>;

fn call(b: &SpIBinder, descriptor: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> R<Parcel> {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    build(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn abi(e: rbabi_intent::AbiError) -> Status {
    Status::Exception { code: EX_BAD_PARCELABLE, message: e.message }
}

fn typed<T: Parcelable>(r: &mut Parcel) -> R<Option<T>> {
    rbbinder::parcelable::read_typed_object(r).map_err(Status::Transport)
}

fn w_intent(d: &mut Parcel, i: &Intent) {
    d.write_i32(1);
    i.write_to_parcel(d);
}

fn w_comp(d: &mut Parcel, c: &ComponentName) {
    d.write_i32(1);
    c.write_to_parcel(d);
}

/// The `package` service.
#[derive(Clone)]
pub struct PmClient {
    pub binder: SpIBinder,
}

impl PmClient {
    pub fn new(binder: SpIBinder) -> PmClient {
        PmClient { binder }
    }

    /// `ServiceManager.getService("package")` against the servicemanager behind `cm`.
    pub fn connect(cm: &SpIBinder) -> R<Option<PmClient>> {
        let mut d = Parcel::new();
        d.write_interface_token("android.os.IServiceManager");
        d.write_str16(crate::install::SERVICE_PACKAGE);
        let mut r = cm.transact(1, &d, 0).map_err(Status::Transport)?;
        Status::read_header(&mut r)?;
        Ok(r.read_strong_binder().map_err(Status::Transport)?.map(PmClient::new))
    }

    fn call(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> R<Parcel> {
        call(&self.binder, PM, code, build)
    }

    pub fn get_package_info(&self, package: &str, flags: i64, user: i32) -> R<Option<PackageInfo>> {
        let mut r = self.call(t::GET_PACKAGE_INFO, |d| {
            d.write_str16(package);
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        typed(&mut r)
    }

    pub fn get_application_info(&self, package: &str, flags: i64, user: i32) -> R<Option<ApplicationInfo>> {
        let mut r = self.call(t::GET_APPLICATION_INFO, |d| {
            d.write_str16(package);
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        typed(&mut r)
    }

    pub fn get_activity_info(&self, component: &ComponentName, flags: i64, user: i32) -> R<Option<ActivityInfo>> {
        let mut r = self.call(t::GET_ACTIVITY_INFO, |d| {
            w_comp(d, component);
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        typed(&mut r)
    }

    pub fn resolve_intent(&self, intent: &Intent, resolved_type: Option<&str>, flags: i64, user: i32) -> R<Option<ResolveInfo>> {
        let mut r = self.call(t::RESOLVE_INTENT, |d| {
            w_intent(d, intent);
            d.write_string16(resolved_type);
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        typed(&mut r)
    }

    fn query(&self, code: u32, intent: &Intent, resolved_type: Option<&str>, flags: i64, user: i32) -> R<Vec<ResolveInfo>> {
        let mut r = self.call(code, |d| {
            w_intent(d, intent);
            d.write_string16(resolved_type);
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        Ok(rbabi_pm::slice::read_slice::<ResolveInfo>(&mut r).map_err(abi)?.unwrap_or_default())
    }

    pub fn query_intent_activities(&self, intent: &Intent, resolved_type: Option<&str>, flags: i64, user: i32) -> R<Vec<ResolveInfo>> {
        self.query(t::QUERY_INTENT_ACTIVITIES, intent, resolved_type, flags, user)
    }
    pub fn query_intent_services(&self, intent: &Intent, resolved_type: Option<&str>, flags: i64, user: i32) -> R<Vec<ResolveInfo>> {
        self.query(t::QUERY_INTENT_SERVICES, intent, resolved_type, flags, user)
    }
    pub fn query_intent_receivers(&self, intent: &Intent, resolved_type: Option<&str>, flags: i64, user: i32) -> R<Vec<ResolveInfo>> {
        self.query(t::QUERY_INTENT_RECEIVERS, intent, resolved_type, flags, user)
    }

    pub fn get_installed_packages(&self, flags: i64, user: i32) -> R<Vec<PackageInfo>> {
        let mut r = self.call(t::GET_INSTALLED_PACKAGES, |d| {
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        Ok(rbabi_pm::slice::read_slice::<PackageInfo>(&mut r).map_err(abi)?.unwrap_or_default())
    }

    pub fn get_installed_applications(&self, flags: i64, user: i32) -> R<Vec<ApplicationInfo>> {
        let mut r = self.call(t::GET_INSTALLED_APPLICATIONS, |d| {
            d.write_i64(flags);
            d.write_i32(user);
        })?;
        Ok(rbabi_pm::slice::read_slice::<ApplicationInfo>(&mut r).map_err(abi)?.unwrap_or_default())
    }

    pub fn get_install_source_info(&self, package: &str, user: i32) -> R<Option<InstallSourceInfo>> {
        let mut r = self.call(t::GET_INSTALL_SOURCE_INFO, |d| {
            d.write_str16(package);
            d.write_i32(user);
        })?;
        typed(&mut r)
    }

    pub fn get_packages_for_uid(&self, uid: i32) -> R<Option<Vec<String>>> {
        let mut r = self.call(t::GET_PACKAGES_FOR_UID, |d| d.write_i32(uid))?;
        Ok(r.read_string_array().map_err(Status::Transport)?.map(|v| v.into_iter().flatten().collect()))
    }

    pub fn get_name_for_uid(&self, uid: i32) -> R<Option<String>> {
        let mut r = self.call(t::GET_NAME_FOR_UID, |d| d.write_i32(uid))?;
        r.read_string16().map_err(Status::Transport)
    }

    pub fn has_system_feature(&self, name: &str, version: i32) -> R<bool> {
        let mut r = self.call(t::HAS_SYSTEM_FEATURE, |d| {
            d.write_str16(name);
            d.write_i32(version);
        })?;
        r.read_bool().map_err(Status::Transport)
    }

    /// `getPackageInstaller()`.
    pub fn installer(&self) -> R<InstallerClient> {
        let mut r = self.call(t::GET_PACKAGE_INSTALLER, |_| {})?;
        let b = r.read_strong_binder().map_err(Status::Transport)?.ok_or_else(|| Status::null_pointer("no installer"))?;
        Ok(InstallerClient { binder: b })
    }

    /// `deletePackageVersioned(versionedPackage, observer = null, userId, flags)`.
    pub fn delete_package(&self, package: &str, user: i32, flags: i32) -> R<()> {
        self.call(t::DELETE_PACKAGE_VERSIONED, |d| {
            d.write_i32(1);
            VersionedPackage { package_name: Some(package.into()), version_code: -1 }.write_to_parcel(d);
            d.write_strong_binder(None);
            d.write_i32(user);
            d.write_i32(flags);
        })
        .map(|_| ())
    }
}

/// `IPackageInstaller`.
#[derive(Clone)]
pub struct InstallerClient {
    pub binder: SpIBinder,
}

impl InstallerClient {
    pub fn create_session(&self, params: &SessionParams, installer_package: &str, user: i32) -> R<i32> {
        let mut r = call(&self.binder, "android.content.pm.IPackageInstaller", rbifaces::r#gen::android::content::pm::i_package_installer::transactions::CREATE_SESSION, |d| {
            d.write_i32(1);
            params.write_to_parcel(d);
            d.write_str16(installer_package);
            d.write_string16(None);
            d.write_i32(user);
        })?;
        r.read_i32().map_err(Status::Transport)
    }

    pub fn open_session(&self, id: i32) -> R<SessionClient> {
        let b = PackageInstallerProxy::new(self.binder.clone()).open_session(id)?;
        Ok(SessionClient { binder: b })
    }

    pub fn abandon_session(&self, id: i32) -> R<()> {
        PackageInstallerProxy::new(self.binder.clone()).abandon_session(id)
    }

    pub fn get_session_info(&self, id: i32) -> R<Option<SessionInfo>> {
        let mut r = call(&self.binder, "android.content.pm.IPackageInstaller", rbifaces::r#gen::android::content::pm::i_package_installer::transactions::GET_SESSION_INFO, |d| d.write_i32(id))?;
        typed(&mut r)
    }

    pub fn get_all_sessions(&self, user: i32) -> R<Vec<SessionInfo>> {
        let mut r = call(&self.binder, "android.content.pm.IPackageInstaller", rbifaces::r#gen::android::content::pm::i_package_installer::transactions::GET_ALL_SESSIONS, |d| d.write_i32(user))?;
        Ok(rbabi_pm::slice::read_slice::<SessionInfo>(&mut r).map_err(abi)?.unwrap_or_default())
    }

    pub fn get_my_sessions(&self, installer_package: &str, user: i32) -> R<Vec<SessionInfo>> {
        let mut r = call(&self.binder, "android.content.pm.IPackageInstaller", rbifaces::r#gen::android::content::pm::i_package_installer::transactions::GET_MY_SESSIONS, |d| {
            d.write_str16(installer_package);
            d.write_i32(user);
        })?;
        Ok(rbabi_pm::slice::read_slice::<SessionInfo>(&mut r).map_err(abi)?.unwrap_or_default())
    }

    pub fn register_callback(&self, callback: &SpIBinder, user: i32) -> R<()> {
        PackageInstallerProxy::new(self.binder.clone()).register_callback(callback, user)
    }

    pub fn unregister_callback(&self, callback: &SpIBinder) -> R<()> {
        PackageInstallerProxy::new(self.binder.clone()).unregister_callback(callback)
    }

    pub fn uninstall(&self, package: &str, caller_package: &str, flags: i32, receiver: &IntentSender, user: i32) -> R<()> {
        PackageInstallerProxy::new(self.binder.clone()).uninstall(&VersionedPackage { package_name: Some(package.into()), version_code: -1 }, caller_package, flags, receiver, user)
    }

    pub fn set_permissions_result(&self, id: i32, accepted: bool) -> R<()> {
        PackageInstallerProxy::new(self.binder.clone()).set_permissions_result(id, accepted)
    }
}

/// `IPackageInstallerSession`.
#[derive(Clone)]
pub struct SessionClient {
    pub binder: SpIBinder,
}

impl SessionClient {
    fn p(&self) -> PackageInstallerSessionProxy {
        PackageInstallerSessionProxy::new(self.binder.clone())
    }

    pub fn open_write(&self, name: &str, offset: i64, length: i64) -> R<OwnedFd> {
        self.p().open_write(name, offset, length)
    }

    /// `PackageInstaller.Session.openWrite` + copy + `fsync` + close, as an app does it.
    pub fn write_file(&self, name: &str, data: &[u8]) -> R<()> {
        use std::io::Write;
        let fd = self.open_write(name, 0, data.len() as i64)?;
        let mut f = crate::bridge::BridgeWriter::new(fd);
        f.write_all(data).map_err(|e| Status::illegal_state(e.to_string()))?;
        f.fsync().map_err(|e| Status::illegal_state(e.to_string()))?;
        f.close().map_err(|e| Status::illegal_state(e.to_string()))
    }

    pub fn commit(&self, receiver: &IntentSender) -> R<()> {
        self.p().commit(receiver, false)
    }
    pub fn close(&self) -> R<()> {
        self.p().close()
    }
    pub fn abandon(&self) -> R<()> {
        self.p().abandon()
    }
    pub fn seal(&self) -> R<()> {
        self.p().seal()
    }
    pub fn names(&self) -> R<Vec<String>> {
        self.p().get_names()
    }
    pub fn set_client_progress(&self, p: f32) -> R<()> {
        self.p().set_client_progress(p)
    }
}

// ---- a status receiver (`IIntentSender`) -----------------------------------------------------------------------------

/// A local `IIntentSender` that records the `fillIn` intents sent to it: what `PendingIntent.getIntentSender()` is in
/// a process that waits for the result of an install.
#[derive(Default)]
pub struct StatusReceiver {
    inner: Arc<ReceiverInner>,
}

#[derive(Default)]
struct ReceiverInner {
    got: Mutex<Vec<Intent>>,
    cv: Condvar,
}

struct ReceiverBinder(Arc<ReceiverInner>);

impl Remotable for ReceiverBinder {
    fn descriptor(&self) -> String {
        IIINTENT_SENDER_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, flags: u32) -> StatusT {
        if code != rbbinder::FIRST_CALL_TRANSACTION {
            return UNKNOWN_TRANSACTION;
        }
        match crate::sender::read_send_request(data) {
            Ok((_, intent)) => {
                self.0.got.lock().unwrap().push(intent);
                self.0.cv.notify_all();
            }
            Err(_) => return BAD_VALUE,
        }
        let _ = flags & FLAG_ONEWAY;
        OK
    }
}

impl StatusReceiver {
    pub fn new() -> StatusReceiver {
        StatusReceiver::default()
    }

    /// The `IntentSender` to hand to `commit` / `uninstall`.
    pub fn sender(&self) -> IntentSender {
        IntentSender::new(SpIBinder::new_local(ReceiverBinder(self.inner.clone())))
    }

    /// Waits until `n` intents arrived (or the timeout) and returns all received so far.
    pub fn wait_for(&self, n: usize, timeout: Duration) -> Vec<Intent> {
        let mut g = self.inner.got.lock().unwrap();
        let deadline = std::time::Instant::now() + timeout;
        while g.len() < n {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            g = self.inner.cv.wait_timeout(g, left).unwrap().0;
        }
        g.clone()
    }
}

/// `(status, message, legacy status, package, session id)` of a received status intent.
pub fn status_of(i: &Intent) -> (i32, Option<String>, i32, Option<String>, i32) {
    let e = i.extras.as_ref().expect("a status intent has extras");
    (
        e.get_int(EXTRA_STATUS),
        e.get_char_sequence(EXTRA_STATUS_MESSAGE).map(|s| s.to_string()),
        e.get_int(EXTRA_LEGACY_STATUS),
        e.get_char_sequence(EXTRA_PACKAGE_NAME).map(|s| s.to_string()),
        e.get_int_or(EXTRA_SESSION_ID, -1),
    )
}

#[allow(unused)]
const _CLASSES: &str = classes::PACKAGE_INFO;
