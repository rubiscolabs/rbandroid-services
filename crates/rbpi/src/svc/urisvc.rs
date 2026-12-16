//! The UriGrantsManager service: the grants core behind a lock, `android.app.IUriGrantsManager` (service `uri_grants`), the
//! URI methods of `IActivityManager` (installed into `rbsvc-am` as a [`CodeHandler`]), and the internal interface
//! (`UriGrantsManagerInternal`) for the task manager, the services and broadcasts.
//!
//! `IUriGrantsManager` is hand-written because two of its methods return `ParceledListSlice` (unmapped for the generator)
//! and `toPackage` may be null (the generated stub would read it as `""`).
//!
//! | `IUriGrantsManager` code | method |
//! |---|---|
//! | 1 | `takePersistableUriPermission(Uri uri, int modeFlags, String toPackage, int userId)` |
//! | 2 | `releasePersistableUriPermission(Uri uri, int modeFlags, String toPackage, int userId)` |
//! | 3 | `grantUriPermissionFromOwner(IBinder owner, int fromUid, String targetPkg, Uri uri, int mode, int sourceUserId, int targetUserId)` |
//! | 4 | `getGrantedUriPermissions(String packageName, int userId)` -> `ParceledListSlice<GrantedUriPermission>` |
//! | 5 | `clearGrantedUriPermissions(String packageName, int userId)` |
//! | 6 | `getUriPermissions(String packageName, boolean incoming, boolean persistedOnly)` -> `ParceledListSlice<UriPermission>` |
//! | 7 | `checkGrantUriPermission_ignoreNonSystem(int sourceUid, String targetPkg, Uri uri, int modeFlags, int userId)` -> int |
//!
//! `IActivityManager`: 60 `checkUriPermission`, 61 `checkContentUriPermissionFull`, 62 `checkUriPermissions`, 63
//! `grantUriPermission`, 64 `revokeUriPermission`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rbabi_intent::{Intent, ParceledListSlice, Uri};
use rbbinder::parcelable::{read_typed_list, read_typed_object, write_typed_object};
use rbbinder::status::{OK, UNEXPECTED_NULL, UNKNOWN_TRANSACTION};
use rbbinder::{FLAG_ONEWAY, PResult, Parcel, Parcelable, Remotable, SpIBinder, Status, StatusT};
use rbsvc_am::{binder_key, CodeHandler};

use crate::core::pi::PiError;
use crate::core::uri::*;
use crate::core::*;
use super::pending::CallerId;

pub const URI_GRANTS_DESCRIPTOR: &str = "android.app.IUriGrantsManager";
/// `Context.URI_GRANTS_SERVICE`.
pub const URI_GRANTS_SERVICE_NAME: &str = "uri_grants";

/// What the service needs from the system on top of [`UriEnv`].
pub trait UriSvcEnv: UriEnv + Send + Sync {
    /// `ActivityManager.checkPermission(permission, pid, uid) == GRANTED` (root and system must answer true).
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool;
    /// `ActivityManagerInternal.handleIncomingUser(pid, uid, userId, allowAll, ALLOW_FULL_ONLY, name, null)`.
    fn handle_incoming_user(&self, pid: i32, uid: i32, user: i32, name: &str) -> Result<i32, PiError>;
    /// The uid of the app process behind an `IApplicationThread` (`getRecordForAppLOSP(caller).uid`).
    fn uid_of_thread(&self, thread: &SpIBinder) -> Option<i32>;
    /// `System.currentTimeMillis()`.
    fn now_ms(&self) -> i64;
    /// Executes an effect (`grantImplicitAccess`, persist scheduling).
    fn apply(&self, _e: &UriEffect) {}
    /// The calling pid is this process (`pid == MY_PID`).
    fn is_system_server_pid(&self, pid: i32) -> bool {
        pid == std::process::id() as i32
    }
}

/// An owner token: the binder `newUriPermissionOwner` returns; its grants die with it.
pub struct OwnerToken {
    id: OwnerId,
    svc: Weak<UgInner>,
}

impl Remotable for OwnerToken {
    fn descriptor(&self) -> String {
        "com.android.server.uri.UriPermissionOwner$ExternalToken".to_string()
    }
    fn on_transact(&self, _code: u32, _data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        UNKNOWN_TRANSACTION
    }
}

impl Drop for OwnerToken {
    fn drop(&mut self) {
        if let Some(i) = self.svc.upgrade() {
            if let Ok(mut g) = i.graveyard.lock() {
                g.push(self.id);
            }
        }
    }
}

pub(crate) struct UgInner {
    grants: Mutex<UriGrants>,
    owners: Mutex<HashMap<u64, (OwnerId, Weak<OwnerToken>)>>,
    graveyard: Mutex<Vec<OwnerId>>,
    env: Arc<dyn UriSvcEnv>,
    store: Option<Arc<dyn UriStore>>,
    me: Weak<UgInner>,
}

/// The UriGrantsManager service. Cheap to clone.
#[derive(Clone)]
pub struct UriGrantsService {
    pub(crate) inner: Arc<UgInner>,
}

fn enforce_not_isolated(who: CallerId, what: &str) -> Result<(), PiError> {
    if is_isolated(who.uid) {
        Err(PiError::Security(format!("Isolated process not allowed to call {what}")))
    } else {
        Ok(())
    }
}

impl UriGrantsService {
    pub fn new(env: Arc<dyn UriSvcEnv>, store: Option<Arc<dyn UriStore>>) -> UriGrantsService {
        UriGrantsService {
            inner: Arc::new_cyclic(|me| UgInner {
                grants: Mutex::new(UriGrants::new()),
                owners: Mutex::new(HashMap::new()),
                graveyard: Mutex::new(Vec::new()),
                env,
                store,
                me: me.clone(),
            }),
        }
    }

    pub fn env(&self) -> &Arc<dyn UriSvcEnv> {
        &self.inner.env
    }

    /// The table, with the owners whose token died removed.
    fn grants(&self) -> MutexGuard<'_, UriGrants> {
        let mut g = self.inner.grants.lock().unwrap();
        let dead: Vec<OwnerId> = std::mem::take(&mut *self.inner.graveyard.lock().unwrap());
        if !dead.is_empty() {
            let mut owners = self.inner.owners.lock().unwrap();
            for id in dead {
                if owners.values().any(|(o, w)| *o == id && w.strong_count() > 0) {
                    continue;
                }
                owners.retain(|_, (o, _)| *o != id);
                g.remove_owner(id);
            }
        }
        g
    }

    fn apply(&self, effects: &[UriEffect]) {
        for e in effects {
            self.inner.env.apply(e);
        }
    }

    /// Runs `f` on the table (tests, dump, other adapters).
    pub fn with_grants<R>(&self, f: impl FnOnce(&mut UriGrants) -> R) -> R {
        f(&mut self.grants())
    }

    // ---- persistence ----

    /// `onSystemReady`: reads the persisted grants.
    pub fn restore(&self) -> Result<usize, String> {
        let Some(store) = self.inner.store.as_ref() else { return Ok(0) };
        let (n, effects) = self.grants().restore(self.inner.env.as_ref(), store.as_ref(), self.inner.env.now_ms())?;
        self.apply(&effects);
        Ok(n)
    }

    /// `writeGrantedUriPermissions`: writes the persisted grants now (the debounce of Android is the caller's: it calls this
    /// 10 s after a [`UriEffect::SchedulePersist`]).
    pub fn persist_now(&self) -> Result<usize, String> {
        let Some(store) = self.inner.store.as_ref() else { return Ok(0) };
        self.grants().persist(store.as_ref())
    }

    // ---- owners (UriGrantsManagerInternal) ----

    /// `newUriPermissionOwner(name)`: the owner's token binder. Keep it as long as the grants should live.
    pub fn new_owner_token(&self, name: &str) -> SpIBinder {
        let id = self.grants().new_owner(name);
        let arc = Arc::new(OwnerToken { id, svc: self.inner.me.clone() });
        let sp = SpIBinder::Local(arc.clone());
        self.inner.owners.lock().unwrap().insert(binder_key(&sp), (id, Arc::downgrade(&arc)));
        sp
    }

    fn owner_of(&self, token: &SpIBinder) -> Option<OwnerId> {
        self.inner.owners.lock().unwrap().get(&binder_key(token)).map(|(o, _)| *o)
    }

    /// `UriPermissionOwner.removeUriPermissions()`.
    pub fn remove_owner_permissions(&self, token: &SpIBinder) {
        if let Some(o) = self.owner_of(token) {
            self.grants().remove_owner_permissions(o);
        }
    }

    /// `revokeUriPermissionFromOwner(token, uri, mode, userId, targetPkg, targetUserId)`.
    pub fn revoke_from_owner(&self, token: &SpIBinder, uri: Option<&Uri>, mode: i32, user_id: i32, target_pkg: Option<&str>, target_user_id: i32) -> Result<(), PiError> {
        let Some(o) = self.owner_of(token) else { return Err(PiError::IllegalArgument(format!("Unknown owner: {}", binder_key(token)))) };
        self.grants().revoke_from_owner(o, uri, mode, user_id, target_pkg, target_user_id)
    }

    // ---- for the task manager, services and broadcasts ----

    /// `checkGrantUriPermissionFromIntent(intent, callingUid, targetPkg, targetUserId[, requireContentUriPermissionFromCaller,
    /// requestHashCode])`.
    #[allow(clippy::too_many_arguments)]
    pub fn check_grant_from_intent(
        &self,
        intent: Option<&Intent>,
        calling_uid: i32,
        target_pkg: &str,
        target_user_id: i32,
        require_content_uri_permission_from_caller: Option<i32>,
        request_hash_code: Option<i32>,
    ) -> Result<Option<NeededUriGrants>, PiError> {
        let mut effects = Vec::new();
        let r = self.grants().check_grant_uri_permission_from_intent(
            self.inner.env.as_ref(),
            &mut effects,
            intent,
            calling_uid,
            target_pkg,
            target_user_id,
            require_content_uri_permission_from_caller,
            request_hash_code,
        );
        self.apply(&effects);
        r
    }

    /// `grantUriPermissionUncheckedFromIntent(needed, owner)`.
    pub fn grant_unchecked_from_intent(&self, needed: Option<&NeededUriGrants>, owner: Option<&SpIBinder>) {
        let o = owner.and_then(|t| self.owner_of(t));
        let e = self.grants().grant_unchecked_from_intent(self.inner.env.as_ref(), needed, o);
        self.apply(&e);
    }

    /// `removeUriPermissionsForPackage(packageName, userHandle, persistable, targetOnly)`.
    pub fn remove_for_package(&self, package: Option<&str>, user: i32, persistable: bool, target_only: bool) -> Result<(), PiError> {
        let e = self.grants().remove_for_package(package, user, persistable, target_only)?;
        self.apply(&e);
        Ok(())
    }

    /// `checkAuthorityGrants(callingUid, cpi, userId, checkUser)`.
    pub fn check_authority_grants(&self, calling_uid: i32, cpi: &ProviderInfo, user_id: i32, check_user: bool) -> bool {
        self.grants().check_authority_grants(calling_uid, cpi, user_id, check_user)
    }

    /// `checkUriPermission(grantUri, uid, modeFlags, isFullAccessForContentUri)` for another service.
    pub fn check_uri_permission(&self, grant_uri: &GrantUri, uid: i32, mode_flags: i32, full: bool) -> Result<bool, PiError> {
        self.grants().check_uri_permission(self.inner.env.as_ref(), grant_uri, uid, mode_flags, full)
    }

    // ---- IUriGrantsManager ----

    pub fn take_persistable_uri_permission(&self, who: CallerId, uri: &Uri, mode: i32, to_package: Option<&str>, user_id: i32) -> Result<(), PiError> {
        self.persistable_guard(who, to_package, "takePersistableUriPermission")?;
        let now = self.inner.env.now_ms();
        let e = self.grants().take_persistable_uri_permission(self.inner.env.as_ref(), who.uid, uri, mode, to_package, user_id, now)?;
        self.apply(&e);
        Ok(())
    }

    pub fn release_persistable_uri_permission(&self, who: CallerId, uri: &Uri, mode: i32, to_package: Option<&str>, user_id: i32) -> Result<(), PiError> {
        self.persistable_guard(who, to_package, "releasePersistableUriPermission")?;
        let e = self.grants().release_persistable_uri_permission(self.inner.env.as_ref(), who.uid, uri, mode, to_package, user_id)?;
        self.apply(&e);
        Ok(())
    }

    fn persistable_guard(&self, who: CallerId, to_package: Option<&str>, what: &str) -> Result<(), PiError> {
        if to_package.is_some() {
            self.enforce(PERM_FORCE_PERSISTABLE_URI_PERMISSIONS, who, what)
        } else {
            enforce_not_isolated(who, what)
        }
    }

    fn enforce(&self, perm: &str, who: CallerId, what: &str) -> Result<(), PiError> {
        if who.uid == ROOT_UID || who.uid == SYSTEM_UID || self.inner.env.check_permission(perm, who.pid, who.uid) {
            Ok(())
        } else {
            Err(PiError::Security(format!("Permission Denial: {what} from pid={}, uid={} requires {perm}", who.pid, who.uid)))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn grant_uri_permission_from_owner(
        &self,
        who: CallerId,
        owner: &SpIBinder,
        from_uid: i32,
        target_pkg: Option<&str>,
        uri: Option<&Uri>,
        mode: i32,
        source_user_id: i32,
        target_user_id: i32,
    ) -> Result<(), PiError> {
        let target_user_id = self.inner.env.handle_incoming_user(who.pid, who.uid, target_user_id, "grantUriPermissionFromOwner")?;
        let Some(o) = self.owner_of(owner) else { return Err(PiError::IllegalArgument(format!("Unknown owner: {}", binder_key(owner)))) };
        let e = self.grants().grant_uri_permission_from_owner(self.inner.env.as_ref(), who.uid, o, from_uid, target_pkg, uri, mode, source_user_id, target_user_id, SYSTEM_UID)?;
        self.apply(&e);
        Ok(())
    }

    pub fn get_granted_uri_permissions(&self, who: CallerId, package: Option<&str>, user_id: i32) -> Result<Vec<GrantedUriPermission>, PiError> {
        self.enforce(PERM_GET_APP_GRANTED_URI_PERMISSIONS, who, "getGrantedUriPermissions")?;
        Ok(self.grants().get_granted_uri_permissions(package, user_id))
    }

    pub fn clear_granted_uri_permissions(&self, who: CallerId, package: &str, user_id: i32) -> Result<(), PiError> {
        self.enforce(PERM_CLEAR_APP_GRANTED_URI_PERMISSIONS, who, "clearGrantedUriPermissions")?;
        let e = self.grants().clear_granted_uri_permissions(package, user_id)?;
        self.apply(&e);
        Ok(())
    }

    pub fn get_uri_permissions(&self, who: CallerId, package: Option<&str>, incoming: bool, persisted_only: bool) -> Result<Vec<UriPermissionInfo>, PiError> {
        enforce_not_isolated(who, "getUriPermissions")?;
        self.grants().get_uri_permissions(self.inner.env.as_ref(), who.uid, package, incoming, persisted_only)
    }

    pub fn check_grant_uri_permission_ignore_non_system(&self, who: CallerId, source_uid: i32, target_pkg: &str, uri: &Uri, mode: i32, user_id: i32) -> Result<i32, PiError> {
        let privileged = who.uid == SYSTEM_UID || who.uid == ROOT_UID || self.inner.env.check_permission(PERM_INTERACT_ACROSS_USERS_FULL, who.pid, who.uid);
        if !privileged {
            return Ok(INVALID_UID);
        }
        let _ci = rbbinder::clear_calling_identity();
        let r = self.grants().check_grant_uri_permission_for(self.inner.env.as_ref(), source_uid, target_pkg, uri, mode, user_id);
        rbbinder::restore_calling_identity(_ci);
        let (t, e) = r?;
        self.apply(&e);
        Ok(t)
    }

    // ---- IActivityManager ----

    /// `checkUriPermission` / `checkContentUriPermissionFull` (`full`).
    #[allow(clippy::too_many_arguments)]
    pub fn am_check_uri_permission(&self, who: CallerId, uri: &Uri, pid: i32, uid: i32, mode: i32, user_id: i32, full: bool) -> Result<bool, PiError> {
        enforce_not_isolated(who, if full { "checkContentUriPermissionFull" } else { "checkUriPermission" })?;
        let sys = self.inner.env.is_system_server_pid(pid);
        self.grants().check_uri_permission_for_caller(self.inner.env.as_ref(), who.uid, sys, uri, uid, mode, user_id, full)
    }

    pub fn am_check_uri_permissions(&self, who: CallerId, uris: &[Uri], pid: i32, uid: i32, mode: i32, user_id: i32) -> Result<Vec<bool>, PiError> {
        enforce_not_isolated(who, "checkUriPermission")?;
        let sys = self.inner.env.is_system_server_pid(pid);
        Ok(self.grants().check_uri_permissions_for_caller(self.inner.env.as_ref(), who.uid, sys, uris, uid, mode, user_id))
    }

    pub fn am_grant_uri_permission(&self, who: CallerId, caller: Option<&SpIBinder>, target_pkg: Option<&str>, uri: &Uri, mode: i32, user_id: i32) -> Result<(), PiError> {
        enforce_not_isolated(who, "grantUriPermission")?;
        let Some(uid) = caller.and_then(|c| self.inner.env.uid_of_thread(c)) else {
            return Err(PiError::Security(format!(
                "Unable to find app for caller {} when granting permission to uri {}",
                caller.map_or("null".to_string(), |c| format!("{:#x}", binder_key(c))),
                GrantUri::new(user_id, uri.clone(), mode)
            )));
        };
        let e = self.grants().grant_uri_permission(self.inner.env.as_ref(), uid, target_pkg, uri, mode, user_id)?;
        self.apply(&e);
        Ok(())
    }

    pub fn am_revoke_uri_permission(&self, who: CallerId, caller: Option<&SpIBinder>, target_pkg: Option<&str>, uri: Option<&Uri>, mode: i32, user_id: i32) -> Result<(), PiError> {
        enforce_not_isolated(who, "revokeUriPermission")?;
        let Some(uid) = caller.and_then(|c| self.inner.env.uid_of_thread(c)) else {
            return Err(PiError::Security(format!(
                "Unable to find app for caller {} when revoking permission to uri {}",
                caller.map_or("null".to_string(), |c| format!("{:#x}", binder_key(c))),
                uri.map_or("null".to_string(), |u| u.to_string())
            )));
        };
        let e = self.grants().revoke_uri_permission(self.inner.env.as_ref(), uid, target_pkg, uri, mode, user_id);
        self.apply(&e);
        Ok(())
    }

    /// A package was uninstalled / force stopped: transient grants from and to it go
    /// (`removeUriPermissionsForPackage(package, user, persistable, targetOnly = false)`).
    pub fn package_removed(&self, package: &str, user_id: i32, persistable: bool) {
        let _ = self.remove_for_package(Some(package), user_id, persistable, false);
    }

    /// The `IUriGrantsManager` binder object (register it as `uri_grants`).
    pub fn binder(&self) -> SpIBinder {
        SpIBinder::new_local(UriGrantsBinder { svc: self.clone() })
    }

    /// The handler for `IActivityManager`'s URI methods.
    pub fn am_handler(&self) -> Arc<UriAmHandler> {
        Arc::new(UriAmHandler { svc: self.clone() })
    }
}

// ---- parcelables ---------------------------------------------------------------------------------------------------------

/// `Parcel.writeParcelable(uri)`: the concrete class name then the data.
fn write_parcelable_uri(p: &mut Parcel, uri: &Uri) {
    p.write_str16(uri.class_name());
    uri.write_to_parcel(p);
}

struct UriPermissionWire(UriPermissionInfo);
impl Parcelable for UriPermissionWire {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_parcelable_uri(p, &self.0.uri);
        p.write_i32(self.0.mode_flags);
        p.write_i64(self.0.persisted_time);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let _class = p.read_string16()?;
        let uri = Uri::read_from_parcel(p)?;
        Ok(UriPermissionWire(UriPermissionInfo { uri, mode_flags: p.read_i32()?, persisted_time: p.read_i64()? }))
    }
}

struct GrantedWire(GrantedUriPermission);
impl Parcelable for GrantedWire {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_parcelable_uri(p, &self.0.uri);
        p.write_string16(self.0.package_name.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let _class = p.read_string16()?;
        let uri = Uri::read_from_parcel(p)?;
        Ok(GrantedWire(GrantedUriPermission { uri, package_name: p.read_string16()? }))
    }
}

/// `android.content.UriPermission` list as a `ParceledListSlice` for tests / other readers.
pub fn write_uri_permission_slice(reply: &mut Parcel, v: Vec<UriPermissionInfo>) {
    let s = ParceledListSlice::new("android.content.UriPermission", v.into_iter().map(UriPermissionWire).collect());
    write_typed_object(reply, Some(&s));
}

/// Reads what [`write_uri_permission_slice`] wrote (after the no-exception header).
pub fn read_uri_permission_slice(r: &mut Parcel) -> PResult<Vec<UriPermissionInfo>> {
    let s = read_typed_object::<ParceledListSlice<UriPermissionWire>>(r)?.unwrap_or_else(ParceledListSlice::empty);
    Ok(s.items.into_iter().map(|w| w.0).collect())
}

/// Reads a `ParceledListSlice<GrantedUriPermission>` reply (after the no-exception header).
pub fn read_granted_slice(r: &mut Parcel) -> PResult<Vec<GrantedUriPermission>> {
    let s = read_typed_object::<ParceledListSlice<GrantedWire>>(r)?.unwrap_or_else(ParceledListSlice::empty);
    Ok(s.items.into_iter().map(|w| w.0).collect())
}

fn fail(reply: &mut Parcel, e: &PiError) -> PResult<()> {
    super::amwire::write_pi_error(reply, e);
    Ok(())
}

/// The registered `IUriGrantsManager` object.
pub struct UriGrantsBinder {
    svc: UriGrantsService,
}

impl UriGrantsBinder {
    fn run(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> PResult<()> {
        let who = CallerId::binder();
        let svc = &self.svc;
        let uri_nn = |d: &mut Parcel| -> PResult<Uri> { read_typed_object::<Uri>(d)?.ok_or(UNEXPECTED_NULL) };
        match code {
            1 | 2 => {
                let uri = uri_nn(d)?;
                let mode = d.read_i32()?;
                let to_package = d.read_string16()?.filter(|s| !s.is_empty());
                let user = d.read_i32()?;
                let r = if code == 1 {
                    svc.take_persistable_uri_permission(who, &uri, mode, to_package.as_deref(), user)
                } else {
                    svc.release_persistable_uri_permission(who, &uri, mode, to_package.as_deref(), user)
                };
                match r {
                    Ok(()) => reply.write_no_exception(),
                    Err(e) => return fail(reply, &e),
                }
            }
            3 => {
                let owner = d.read_strong_binder()?;
                let from_uid = d.read_i32()?;
                let target_pkg = d.read_string16()?;
                let uri = read_typed_object::<Uri>(d)?;
                let mode = d.read_i32()?;
                let source_user = d.read_i32()?;
                let target_user = d.read_i32()?;
                let Some(owner) = owner else { return fail(reply, &PiError::IllegalArgument("Unknown owner: null".into())) };
                match svc.grant_uri_permission_from_owner(who, &owner, from_uid, target_pkg.as_deref(), uri.as_ref(), mode, source_user, target_user) {
                    Ok(()) => reply.write_no_exception(),
                    Err(e) => return fail(reply, &e),
                }
            }
            4 => {
                let package = d.read_string16()?;
                let user = d.read_i32()?;
                match svc.get_granted_uri_permissions(who, package.as_deref(), user) {
                    Ok(v) => {
                        reply.write_no_exception();
                        let s = ParceledListSlice::new("android.app.GrantedUriPermission", v.into_iter().map(GrantedWire).collect());
                        write_typed_object(reply, Some(&s));
                    }
                    Err(e) => return fail(reply, &e),
                }
            }
            5 => {
                let package = d.read_string16()?.unwrap_or_default();
                let user = d.read_i32()?;
                match svc.clear_granted_uri_permissions(who, &package, user) {
                    Ok(()) => reply.write_no_exception(),
                    Err(e) => return fail(reply, &e),
                }
            }
            6 => {
                let package = d.read_string16()?;
                let incoming = d.read_bool()?;
                let persisted_only = d.read_bool()?;
                match svc.get_uri_permissions(who, package.as_deref(), incoming, persisted_only) {
                    Ok(v) => {
                        reply.write_no_exception();
                        write_uri_permission_slice(reply, v);
                    }
                    Err(e) => return fail(reply, &e),
                }
            }
            7 => {
                let source_uid = d.read_i32()?;
                let target_pkg = d.read_string16()?.unwrap_or_default();
                let uri = uri_nn(d)?;
                let mode = d.read_i32()?;
                let user = d.read_i32()?;
                match svc.check_grant_uri_permission_ignore_non_system(who, source_uid, &target_pkg, &uri, mode, user) {
                    Ok(v) => {
                        reply.write_no_exception();
                        reply.write_i32(v);
                    }
                    Err(e) => return fail(reply, &e),
                }
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

impl Remotable for UriGrantsBinder {
    fn descriptor(&self) -> String {
        URI_GRANTS_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        if !(1..=7).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(URI_GRANTS_DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        let mut out = Parcel::new();
        match self.run(code, data, &mut out) {
            Ok(()) => {
                if !oneway {
                    *reply = out;
                }
                OK
            }
            Err(s) => s,
        }
    }
}

// ---- the IActivityManager part -----------------------------------------------------------------------------------------

const URI_CODES: &[u32] = &[60, 61, 62, 63, 64];

/// `IActivityManager.{checkUriPermission, checkContentUriPermissionFull, checkUriPermissions, grantUriPermission,
/// revokeUriPermission}` for `rbsvc-am`.
pub struct UriAmHandler {
    svc: UriGrantsService,
}

impl UriAmHandler {
    fn run(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> PResult<()> {
        let who = CallerId::binder();
        let svc = &self.svc;
        let granted = |b: bool| if b { 0 } else { -1 };
        match code {
            60 | 61 => {
                // checkUriPermission(uri, pid, uid, mode, userId, callerToken) / checkContentUriPermissionFull(uri, pid, uid, mode, userId)
                let uri = read_typed_object::<Uri>(d)?;
                let (pid, uid, mode, user) = (d.read_i32()?, d.read_i32()?, d.read_i32()?, d.read_i32()?);
                let Some(uri) = uri else { return fail(reply, &PiError::NullPointer("uri".into())) };
                match svc.am_check_uri_permission(who, &uri, pid, uid, mode, user, code == 61) {
                    Ok(b) => {
                        reply.write_no_exception();
                        reply.write_i32(granted(b));
                    }
                    Err(e) => return fail(reply, &e),
                }
            }
            62 => {
                let uris = read_typed_list::<Uri>(d)?.unwrap_or_default();
                let (pid, uid, mode, user) = (d.read_i32()?, d.read_i32()?, d.read_i32()?, d.read_i32()?);
                match svc.am_check_uri_permissions(who, &uris, pid, uid, mode, user) {
                    Ok(v) => {
                        reply.write_no_exception();
                        let ints: Vec<i32> = v.into_iter().map(granted).collect();
                        reply.write_i32_array(Some(&ints));
                    }
                    Err(e) => return fail(reply, &e),
                }
            }
            63 => {
                let caller = d.read_strong_binder()?;
                let target = d.read_string16()?;
                let uri = read_typed_object::<Uri>(d)?;
                let (mode, user) = (d.read_i32()?, d.read_i32()?);
                let Some(uri) = uri else { return fail(reply, &PiError::NullPointer("uri".into())) };
                match svc.am_grant_uri_permission(who, caller.as_ref(), target.as_deref(), &uri, mode, user) {
                    Ok(()) => reply.write_no_exception(),
                    Err(e) => return fail(reply, &e),
                }
            }
            64 => {
                let caller = d.read_strong_binder()?;
                let target = d.read_string16()?;
                let uri = read_typed_object::<Uri>(d)?;
                let (mode, user) = (d.read_i32()?, d.read_i32()?);
                match svc.am_revoke_uri_permission(who, caller.as_ref(), target.as_deref(), uri.as_ref(), mode, user) {
                    Ok(()) => reply.write_no_exception(),
                    Err(e) => return fail(reply, &e),
                }
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

impl CodeHandler for UriAmHandler {
    fn codes(&self) -> &[u32] {
        URI_CODES
    }
    fn transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        match self.run(code, data, reply) {
            Ok(()) => OK,
            Err(s) => s,
        }
    }
    /// `finishForceStopPackageLocked`: transient URI grants from and to the package are removed (persistable ones stay).
    fn package_force_stopped(&self, package: &str, user_id: i32) {
        self.svc.package_removed(package, user_id, false);
    }
}

#[allow(dead_code)]
fn _status_is_used(_: Status) {}
