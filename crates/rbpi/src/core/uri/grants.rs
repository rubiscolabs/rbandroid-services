//! The grants table and the rules of `UriGrantsManagerService`.

use std::collections::{BTreeMap, BTreeSet};

use rbabi_intent::consts::*;
use rbabi_intent::{Intent, Uri, Value};

use super::*;

/// One `UriPermission`.
#[derive(Clone, Debug)]
pub struct UriPermission {
    pub target_user_id: i32,
    pub source_pkg: String,
    pub target_pkg: String,
    pub target_uid: i32,
    pub uri: GrantUri,
    /// Allowed modes: always `owned | global | persisted`.
    pub mode_flags: i32,
    pub owned_mode_flags: i32,
    pub global_mode_flags: i32,
    pub persistable_mode_flags: i32,
    pub persisted_mode_flags: i32,
    pub persisted_create_time: i64,
    read_owners: Option<BTreeSet<OwnerId>>,
    write_owners: Option<BTreeSet<OwnerId>>,
}

impl UriPermission {
    fn new(source_pkg: &str, target_pkg: &str, target_uid: i32, uri: GrantUri) -> UriPermission {
        UriPermission {
            target_user_id: user_id_of(target_uid),
            source_pkg: source_pkg.to_string(),
            target_pkg: target_pkg.to_string(),
            target_uid,
            uri,
            mode_flags: 0,
            owned_mode_flags: 0,
            global_mode_flags: 0,
            persistable_mode_flags: 0,
            persisted_mode_flags: 0,
            persisted_create_time: INVALID_TIME,
            read_owners: None,
            write_owners: None,
        }
    }

    fn update_mode_flags(&mut self) {
        self.mode_flags = self.owned_mode_flags | self.global_mode_flags | self.persisted_mode_flags;
    }

    /// `getStrength(modeFlags)`.
    pub fn strength(&self, mode_flags: i32) -> i32 {
        let m = mode_flags & RW;
        if self.persistable_mode_flags & m == m {
            STRENGTH_PERSISTABLE
        } else if self.global_mode_flags & m == m {
            STRENGTH_GLOBAL
        } else if self.owned_mode_flags & m == m {
            STRENGTH_OWNED
        } else {
            STRENGTH_NONE
        }
    }

    /// `takePersistableModes`; `true` if persisting is needed.
    fn take_persistable_modes(&mut self, mode_flags: i32, now: i64) -> bool {
        let m = mode_flags & RW;
        if m & self.persistable_mode_flags != m {
            return false;
        }
        let before = self.persisted_mode_flags;
        self.persisted_mode_flags |= self.persistable_mode_flags & m;
        if self.persisted_mode_flags != 0 {
            self.persisted_create_time = now;
        }
        self.update_mode_flags();
        self.persisted_mode_flags != before
    }

    /// `releasePersistableModes`.
    fn release_persistable_modes(&mut self, mode_flags: i32) -> bool {
        let m = mode_flags & RW;
        let before = self.persisted_mode_flags;
        self.persisted_mode_flags &= !m;
        if self.persisted_mode_flags == 0 {
            self.persisted_create_time = INVALID_TIME;
        }
        self.update_mode_flags();
        self.persisted_mode_flags != before
    }

    /// `initPersistedModes`.
    fn init_persisted_modes(&mut self, mode_flags: i32, created: i64) {
        let m = mode_flags & RW;
        self.persistable_mode_flags = m;
        self.persisted_mode_flags = m;
        self.persisted_create_time = created;
        self.update_mode_flags();
    }

    pub fn read_owners(&self) -> Vec<OwnerId> {
        self.read_owners.iter().flatten().copied().collect()
    }
    pub fn write_owners(&self) -> Vec<OwnerId> {
        self.write_owners.iter().flatten().copied().collect()
    }
}

type PermKey = (i32, GrantUri);

#[derive(Default, Clone, Debug)]
struct Owner {
    name: String,
    read_perms: BTreeSet<PermKey>,
    write_perms: BTreeSet<PermKey>,
}

/// The grants table (`mGrantedUriPermissions` + the `UriPermissionOwner`s).
#[derive(Default)]
pub struct UriGrants {
    pub(super) perms: BTreeMap<i32, BTreeMap<GrantUri, UriPermission>>,
    owners: BTreeMap<OwnerId, Owner>,
    next_owner: u64,
    pub(super) dirty: bool,
    /// `mLaunchToContentUrisWithoutCallerReadPermission`.
    launch_uris: BTreeMap<i32, BTreeSet<String>>,
}

fn sec(m: String) -> UriError {
    UriError::Security(m)
}

impl UriGrants {
    pub fn new() -> UriGrants {
        UriGrants::default()
    }

    /// Restores one persisted grant (`readGrantedUriPermissionsLocked`).
    pub(super) fn restore_one(&mut self, source_pkg: &str, target_pkg: &str, target_uid: i32, g: &GrantUri, mode_flags: i32, created: i64) {
        self.find_or_create(source_pkg, target_pkg, target_uid, g).init_persisted_modes(mode_flags, created);
    }

    // ---- reads ----

    /// The permission of `target_uid` on exactly `uri` (`findUriPermissionLocked`).
    pub fn find(&self, target_uid: i32, uri: &GrantUri) -> Option<&UriPermission> {
        self.perms.get(&target_uid)?.get(uri)
    }

    /// All permissions of a uid.
    pub fn permissions_of(&self, target_uid: i32) -> Vec<&UriPermission> {
        self.perms.get(&target_uid).map(|m| m.values().collect()).unwrap_or_default()
    }

    /// Total number of permission records.
    pub fn len(&self) -> usize {
        self.perms.values().map(|m| m.len()).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.perms.is_empty()
    }

    /// The persisting debounce is pending (a persistable change happened since the last [`UriGrants::persist`]).
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    // ---- low level mutators (UriPermission/UriPermissionOwner) ----

    fn find_or_create(&mut self, source_pkg: &str, target_pkg: &str, target_uid: i32, uri: &GrantUri) -> &mut UriPermission {
        self.perms
            .entry(target_uid)
            .or_default()
            .entry(uri.clone())
            .or_insert_with(|| UriPermission::new(source_pkg, target_pkg, target_uid, uri.clone()))
    }

    fn perm_mut(&mut self, k: &PermKey) -> Option<&mut UriPermission> {
        self.perms.get_mut(&k.0)?.get_mut(&k.1)
    }

    /// `UriPermission.grantModes`.
    fn grant_modes(&mut self, k: &PermKey, mode_flags: i32, owner: Option<OwnerId>) {
        let persistable = mode_flags & FLAG_GRANT_PERSISTABLE_URI_PERMISSION != 0;
        let m = mode_flags & RW;
        let mut add_read = false;
        let mut add_write = false;
        {
            let Some(p) = self.perm_mut(k) else { return };
            if persistable {
                p.persistable_mode_flags |= m;
            }
            match owner {
                None => p.global_mode_flags |= m,
                Some(o) => {
                    if m & FLAG_GRANT_READ_URI_PERMISSION != 0 {
                        if p.read_owners.is_none() {
                            p.read_owners = Some(BTreeSet::new());
                            p.owned_mode_flags |= FLAG_GRANT_READ_URI_PERMISSION;
                            p.update_mode_flags();
                        }
                        add_read = p.read_owners.as_mut().unwrap().insert(o);
                    }
                    if m & FLAG_GRANT_WRITE_URI_PERMISSION != 0 {
                        if p.write_owners.is_none() {
                            p.write_owners = Some(BTreeSet::new());
                            p.owned_mode_flags |= FLAG_GRANT_WRITE_URI_PERMISSION;
                            p.update_mode_flags();
                        }
                        add_write = p.write_owners.as_mut().unwrap().insert(o);
                    }
                }
            }
            p.update_mode_flags();
        }
        if let Some(o) = owner {
            if let Some(ow) = self.owners.get_mut(&o) {
                if add_read {
                    ow.read_perms.insert(k.clone());
                }
                if add_write {
                    ow.write_perms.insert(k.clone());
                }
            }
        }
    }

    /// `UriPermission.revokeModes`; returns `persistChanged`.
    fn revoke_modes(&mut self, k: &PermKey, mode_flags: i32, including_owners: bool) -> bool {
        let persistable = mode_flags & FLAG_GRANT_PERSISTABLE_URI_PERMISSION != 0;
        let m = mode_flags & RW;
        let mut drop_read: Vec<OwnerId> = Vec::new();
        let mut drop_write: Vec<OwnerId> = Vec::new();
        let changed;
        {
            let Some(p) = self.perm_mut(k) else { return false };
            let before = p.persisted_mode_flags;
            if m & FLAG_GRANT_READ_URI_PERMISSION != 0 {
                if persistable {
                    p.persistable_mode_flags &= !FLAG_GRANT_READ_URI_PERMISSION;
                    p.persisted_mode_flags &= !FLAG_GRANT_READ_URI_PERMISSION;
                }
                p.global_mode_flags &= !FLAG_GRANT_READ_URI_PERMISSION;
                if p.read_owners.is_some() && including_owners {
                    p.owned_mode_flags &= !FLAG_GRANT_READ_URI_PERMISSION;
                    drop_read = p.read_owners.take().unwrap().into_iter().collect();
                }
            }
            if m & FLAG_GRANT_WRITE_URI_PERMISSION != 0 {
                if persistable {
                    p.persistable_mode_flags &= !FLAG_GRANT_WRITE_URI_PERMISSION;
                    p.persisted_mode_flags &= !FLAG_GRANT_WRITE_URI_PERMISSION;
                }
                p.global_mode_flags &= !FLAG_GRANT_WRITE_URI_PERMISSION;
                if p.write_owners.is_some() && including_owners {
                    p.owned_mode_flags &= !FLAG_GRANT_WRITE_URI_PERMISSION;
                    drop_write = p.write_owners.take().unwrap().into_iter().collect();
                }
            }
            if p.persisted_mode_flags == 0 {
                p.persisted_create_time = INVALID_TIME;
            }
            p.update_mode_flags();
            changed = p.persisted_mode_flags != before;
        }
        for o in drop_read {
            if let Some(ow) = self.owners.get_mut(&o) {
                ow.read_perms.remove(k);
            }
        }
        for o in drop_write {
            if let Some(ow) = self.owners.get_mut(&o) {
                ow.write_perms.remove(k);
            }
        }
        changed
    }

    /// `removeUriPermissionIfNeededLocked`: drop a permission that has no mode left.
    fn remove_if_needed(&mut self, k: &PermKey) {
        let empty_modes = self.perms.get(&k.0).and_then(|m| m.get(&k.1)).is_some_and(|p| p.mode_flags == 0);
        if !empty_modes {
            return;
        }
        if let Some(m) = self.perms.get_mut(&k.0) {
            m.remove(&k.1);
            if m.is_empty() {
                self.perms.remove(&k.0);
            }
        }
    }

    // ---- owners ----

    /// `UriGrantsManagerInternal.newUriPermissionOwner(name)`.
    pub fn new_owner(&mut self, name: &str) -> OwnerId {
        self.next_owner += 1;
        let id = OwnerId(self.next_owner);
        self.owners.insert(id, Owner { name: name.to_string(), ..Default::default() });
        id
    }

    pub fn owner_exists(&self, o: OwnerId) -> bool {
        self.owners.contains_key(&o)
    }

    pub fn owner_name(&self, o: OwnerId) -> Option<&str> {
        self.owners.get(&o).map(|o| o.name.as_str())
    }

    /// `UriPermissionOwner.removeUriPermission(grantUri, mode, targetPkg, targetUserId)`.
    fn owner_remove(&mut self, owner: OwnerId, grant_uri: Option<&GrantUri>, mode: i32, target_pkg: Option<&str>, target_user_id: i32) -> Vec<UriEffect> {
        let mut to_remove: Vec<PermKey> = Vec::new();
        let matches = |p: &UriPermission| -> bool {
            if let Some(g) = grant_uri {
                if *g != p.uri {
                    return false;
                }
            }
            if let Some(t) = target_pkg {
                if t != p.target_pkg {
                    return false;
                }
            }
            if target_user_id != USER_ALL && target_user_id != p.target_user_id {
                return false;
            }
            true
        };
        for write in [false, true] {
            if (mode & if write { FLAG_GRANT_WRITE_URI_PERMISSION } else { FLAG_GRANT_READ_URI_PERMISSION }) == 0 {
                continue;
            }
            let keys: Vec<PermKey> = match self.owners.get(&owner) {
                Some(o) => (if write { &o.write_perms } else { &o.read_perms }).iter().cloned().collect(),
                None => return Vec::new(),
            };
            for k in keys {
                let ok = self.perms.get(&k.0).and_then(|m| m.get(&k.1)).is_some_and(&matches);
                if !ok {
                    continue;
                }
                // perm.removeReadOwner(this); it.remove()
                if let Some(p) = self.perm_mut(&k) {
                    let set = if write { &mut p.write_owners } else { &mut p.read_owners };
                    let removed = set.as_mut().is_some_and(|s| s.remove(&owner));
                    if removed && set.as_ref().is_some_and(|s| s.is_empty()) {
                        *set = None;
                        p.owned_mode_flags &= !(if write { FLAG_GRANT_WRITE_URI_PERMISSION } else { FLAG_GRANT_READ_URI_PERMISSION });
                        p.update_mode_flags();
                    }
                }
                if let Some(o) = self.owners.get_mut(&owner) {
                    (if write { &mut o.write_perms } else { &mut o.read_perms }).remove(&k);
                }
                to_remove.push(k);
            }
        }
        for k in &to_remove {
            self.remove_if_needed(k);
        }
        Vec::new()
    }

    /// `UriPermissionOwner.removeUriPermissions()`: revoke everything the owner holds (the owner stays usable).
    pub fn remove_owner_permissions(&mut self, owner: OwnerId) {
        self.owner_remove(owner, None, RW, None, USER_ALL);
    }

    /// The owner token died (its activity/service/drag is gone): its grants go with it and the owner is forgotten.
    pub fn remove_owner(&mut self, owner: OwnerId) {
        self.remove_owner_permissions(owner);
        self.owners.remove(&owner);
    }

    /// `revokeUriPermissionFromOwner(token, uri, mode, userId, targetPkg, targetUserId)`.
    pub fn revoke_from_owner(&mut self, owner: OwnerId, uri: Option<&Uri>, mode: i32, user_id: i32, target_pkg: Option<&str>, target_user_id: i32) -> Result<(), UriError> {
        if !self.owners.contains_key(&owner) {
            return Err(UriError::IllegalArgument(format!("Unknown owner: {}", owner.0)));
        }
        let g = uri.map(|u| GrantUri::new(user_id, u.clone(), mode));
        self.owner_remove(owner, g.as_ref(), mode, target_pkg, target_user_id);
        Ok(())
    }

    // ---- checks ----

    /// `checkUriPermissionLocked(grantUri, uid, modeFlags)`: a grant (or a prefix grant) of enough strength.
    pub fn check_uri_permission_locked(&self, grant_uri: &GrantUri, uid: i32, mode_flags: i32) -> bool {
        let persistable = mode_flags & FLAG_GRANT_PERSISTABLE_URI_PERMISSION != 0;
        let min_strength = if persistable { STRENGTH_PERSISTABLE } else { STRENGTH_OWNED };
        // Root gets to do everything.
        if uid == 0 {
            return true;
        }
        let Some(perms) = self.perms.get(&uid) else { return false };
        if let Some(exact) = perms.get(grant_uri) {
            if exact.strength(mode_flags) >= min_strength {
                return true;
            }
        }
        // No exact match, look for prefixes
        perms.values().any(|p| p.uri.prefix && grant_uri.uri.is_path_prefix_match(&p.uri.uri) && p.strength(mode_flags) >= min_strength)
    }

    /// `checkHoldingPermissionsUnlocked(pi, grantUri, uid, modeFlags)`.
    pub fn check_holding_permissions(&self, env: &dyn UriEnv, pi: &ProviderInfo, grant_uri: &GrantUri, uid: i32, mode_flags: i32) -> bool {
        if user_id_of(uid) != grant_uri.source_user_id && !env.check_component_permission(PERM_INTERACT_ACROSS_USERS, uid, -1, true) {
            return false;
        }
        self.check_holding_permissions_internal(env, pi, grant_uri, uid, mode_flags, true)
    }

    /// `checkHoldingPermissionsInternalUnlocked`.
    pub fn check_holding_permissions_internal(&self, env: &dyn UriEnv, pi: &ProviderInfo, grant_uri: &GrantUri, uid: i32, mode_flags: i32, consider_uid_permissions: bool) -> bool {
        if pi.uid == uid {
            return true;
        } else if !pi.exported {
            return false;
        }
        let mut read_met = mode_flags & FLAG_GRANT_READ_URI_PERMISSION == 0;
        let mut write_met = mode_flags & FLAG_GRANT_WRITE_URI_PERMISSION == 0;

        // check if target holds top-level <provider> permissions
        if !read_met && consider_uid_permissions && pi.read_permission.as_deref().is_some_and(|p| env.check_uid_permission(p, uid)) {
            read_met = true;
        }
        if !write_met && consider_uid_permissions && pi.write_permission.as_deref().is_some_and(|p| env.check_uid_permission(p, uid)) {
            write_met = true;
        }

        // track if unprotected read/write is allowed; any denied <path-permission> below removes this ability
        let mut allow_default_read = pi.read_permission.is_none();
        let mut allow_default_write = pi.write_permission.is_none();

        // check if target holds any <path-permission> that match uri (last to first)
        let path = grant_uri.uri.path();
        let mut i = pi.path_permissions.len();
        while i > 0 && (!read_met || !write_met) {
            i -= 1;
            let pp = &pi.path_permissions[i];
            if pp.pattern.matches(path.as_deref()) {
                if !read_met {
                    if let Some(perm) = pp.read_permission.as_deref() {
                        if consider_uid_permissions && env.check_uid_permission(perm, uid) {
                            read_met = true;
                        } else {
                            allow_default_read = false;
                        }
                    }
                }
                if !write_met {
                    if let Some(perm) = pp.write_permission.as_deref() {
                        if consider_uid_permissions && env.check_uid_permission(perm, uid) {
                            write_met = true;
                        } else {
                            allow_default_write = false;
                        }
                    }
                }
            }
        }

        // grant unprotected <provider> read/write, if not blocked by <path-permission> above
        if allow_default_read {
            read_met = true;
        }
        if allow_default_write {
            write_met = true;
        }

        // If this provider says that grants are always required, we need to consult it directly
        let force_met = if pi.force_uri_permissions {
            let provider_user = user_id_of(pi.uid);
            let client_user = user_id_of(uid);
            if provider_user == client_user {
                env.check_provider_uri_permission(&grant_uri.uri, provider_user, uid, mode_flags)
            } else {
                // The provider can't track cross-user permissions, so we have to assume they're always denied
                false
            }
        } else {
            true
        };
        read_met && write_met && force_met
    }

    fn provider_for(env: &dyn UriEnv, grant_uri: &GrantUri, calling_uid: i32) -> Option<ProviderInfo> {
        let authority = grant_uri.uri.authority()?;
        env.resolve_content_provider(&authority, grant_uri.source_user_id, calling_uid)
    }

    /// `isContentUriWithAccessModeFlags`.
    fn is_content_uri_with_access_mode_flags(grant_uri: &GrantUri, mode_flags: i32) -> bool {
        is_access_uri_mode(mode_flags) && grant_uri.uri.scheme().as_deref() == Some("content")
    }

    /// `checkContentUriPermissionFullUnlocked(grantUri, uid, modeFlags)`.
    pub fn check_content_uri_permission_full(&self, env: &dyn UriEnv, grant_uri: &GrantUri, uid: i32, mode_flags: i32) -> Result<bool, UriError> {
        if uid < 0 {
            return Err(UriError::IllegalArgument(format!("Uid must be positive for the content URI permission check of {}", grant_uri.uri)));
        }
        if !Self::is_content_uri_with_access_mode_flags(grant_uri, mode_flags) {
            return Err(UriError::IllegalArgument(format!(
                "The URI must be a content URI and the mode flags must be at least read and/or write for the content URI permission check of {}",
                grant_uri.uri
            )));
        }
        let appid = app_id(uid);
        if appid == SYSTEM_UID || appid == ROOT_UID {
            return Ok(true);
        }
        // Retrieve the URI's content provider
        let Some(pi) = Self::provider_for(env, grant_uri, uid) else { return Ok(false) };
        // Check if it has general permission to the URI's content provider
        if self.check_holding_permissions(env, &pi, grant_uri, uid, mode_flags) {
            return Ok(true);
        }
        // Check if it has explicitly granted permissions to the URI
        Ok(self.check_uri_permission_locked(grant_uri, uid, mode_flags))
    }

    /// `UriGrantsManagerInternal.checkUriPermission(grantUri, uid, modeFlags, isFullAccessForContentUri)`.
    pub fn check_uri_permission(&self, env: &dyn UriEnv, grant_uri: &GrantUri, uid: i32, mode_flags: i32, full_access_for_content_uri: bool) -> Result<bool, UriError> {
        if full_access_for_content_uri {
            return self.check_content_uri_permission_full(env, grant_uri, uid, mode_flags);
        }
        Ok(self.check_uri_permission_locked(grant_uri, uid, mode_flags))
    }

    /// `ActivityManagerService.checkUriPermission` (+ `checkContentUriPermissionFull`): `pid == MY_PID` is always granted,
    /// a uid the caller may not see is denied, otherwise the table decides. `Ok(true)` = `PERMISSION_GRANTED`.
    #[allow(clippy::too_many_arguments)]
    pub fn check_uri_permission_for_caller(
        &self,
        env: &dyn UriEnv,
        calling_uid: i32,
        pid_is_system_server: bool,
        uri: &Uri,
        uid: i32,
        mode_flags: i32,
        user_id: i32,
        full: bool,
    ) -> Result<bool, UriError> {
        if pid_is_system_server {
            return Ok(true);
        }
        if uid != ROOT_UID && env.filter_app_access_uid(uid, calling_uid) {
            return Ok(false);
        }
        self.check_uri_permission(env, &GrantUri::new(user_id, uri.clone(), mode_flags), uid, mode_flags, full)
    }

    /// `ActivityManagerService.checkUriPermissions`: one answer per URI (a URI may name its own user).
    #[allow(clippy::too_many_arguments)]
    pub fn check_uri_permissions_for_caller(
        &self,
        env: &dyn UriEnv,
        calling_uid: i32,
        pid_is_system_server: bool,
        uris: &[Uri],
        uid: i32,
        mode_flags: i32,
        user_id: i32,
    ) -> Vec<bool> {
        uris.iter()
            .map(|u| {
                let u_user = user_id_from_uri(u, user_id);
                self.check_uri_permission_for_caller(env, calling_uid, pid_is_system_server, &uri_without_user_id(u), uid, mode_flags, u_user, false).unwrap_or(false)
            })
            .collect()
    }

    /// `checkAuthorityGrantsLocked(callingUid, cpi, userId, checkUser)`: did the provider grant any URI to this uid?
    pub fn check_authority_grants(&self, calling_uid: i32, cpi: &ProviderInfo, user_id: i32, check_user: bool) -> bool {
        let Some(perms) = self.perms.get(&calling_uid) else { return false };
        perms.keys().rev().any(|g| (g.source_user_id == user_id || !check_user) && cpi.matches_authority(g.uri.authority().as_deref()))
    }

    // ---- granting ----

    /// `checkGrantUriPermissionUnlocked(callingUid, targetPkg, grantUri, modeFlags, lastTargetUid)`: may `calling_uid` grant
    /// `target_pkg` access to the URI? Returns the target uid when a grant must be made, `-1` when not needed (the target
    /// already has access, or the URI/mode is not grantable at all); `Err(SecurityException)` when `calling_uid` may not grant.
    pub fn check_grant_uri_permission(
        &self,
        env: &dyn UriEnv,
        effects: &mut Vec<UriEffect>,
        calling_uid: i32,
        target_pkg: Option<&str>,
        grant_uri: &GrantUri,
        mode_flags: i32,
        last_target_uid: i32,
    ) -> Result<i32, UriError> {
        if !Self::is_content_uri_with_access_mode_flags(grant_uri, mode_flags) {
            return Ok(-1);
        }
        // Bail early if system is trying to hand out permissions directly; it must always grant on behalf of someone.
        let calling_app_id = app_id(calling_uid);
        if calling_app_id == SYSTEM_UID || calling_app_id == ROOT_UID {
            let auth = grant_uri.uri.authority();
            if auth.as_deref() == Some("com.android.settings.files") || auth.as_deref() == Some("com.android.settings.module_licenses") {
                // Exempted authorities (cropping user photos / sharing license html in Settings)
            } else {
                return Ok(-1);
            }
        }
        let Some(pi) = Self::provider_for(env, grant_uri, calling_uid) else { return Ok(-1) };

        let mut target_uid = last_target_uid;
        if target_uid < 0 {
            if let Some(tp) = target_pkg {
                match env.package_uid(tp, user_id_of(calling_uid)) {
                    Some(u) => target_uid = u,
                    None => return Ok(-1),
                }
            }
        }

        let mut target_holds_permission = false;
        if target_uid >= 0 {
            // First...  does the target actually need this permission?
            if self.check_holding_permissions(env, &pi, grant_uri, target_uid, mode_flags) {
                target_holds_permission = true;
            }
        } else {
            // First...  there is no target package, so can anyone access it?
            let mut allowed = pi.exported;
            if mode_flags & FLAG_GRANT_READ_URI_PERMISSION != 0 && pi.read_permission.is_some() {
                allowed = false;
            }
            if mode_flags & FLAG_GRANT_WRITE_URI_PERMISSION != 0 && pi.write_permission.is_some() {
                allowed = false;
            }
            let path = grant_uri.uri.path();
            for pp in &pi.path_permissions {
                if pp.pattern.matches(path.as_deref()) {
                    if mode_flags & FLAG_GRANT_READ_URI_PERMISSION != 0 && pp.read_permission.is_some() {
                        allowed = false;
                    }
                    if mode_flags & FLAG_GRANT_WRITE_URI_PERMISSION != 0 && pp.write_permission.is_some() {
                        allowed = false;
                    }
                    break;
                }
            }
            if allowed {
                target_holds_permission = true;
            }
        }

        if pi.force_uri_permissions {
            // When provider requires dynamic permission checks, the only way to be safe is to issue permission grants for
            // each item by assuming no generic access
            target_holds_permission = false;
        }

        let basic_grant = mode_flags & (FLAG_GRANT_PERSISTABLE_URI_PERMISSION | FLAG_GRANT_PREFIX_URI_PERMISSION) == 0;
        if basic_grant && target_holds_permission {
            // When caller holds permission, and this is a simple permission grant, we can skip generating any bookkeeping
            effects.push(UriEffect::GrantImplicitAccess {
                target_user_id: user_id_of(target_uid),
                target_app_id: app_id(target_uid),
                provider_uid: pi.uid,
                direct: false,
                retain_on_update: false,
            });
            return Ok(-1);
        }

        // There is a special cross user grant if the target is on another user and apps on the current user can access
        // the uri without any uid permissions.
        let special_cross_user_grant = target_uid >= 0
            && user_id_of(target_uid) != grant_uri.source_user_id
            && self.check_holding_permissions_internal(env, &pi, grant_uri, calling_uid, mode_flags, false);

        // Second...  is the provider allowing granting of URI permissions?
        let mut grant_allowed = pi.grant_uri_permissions;
        if !pi.uri_permission_patterns.is_empty() {
            let path = grant_uri.uri.path();
            grant_allowed = pi.uri_permission_patterns.iter().any(|p| p.matches(path.as_deref()));
        }
        if !grant_allowed {
            if special_cross_user_grant {
                // only okay issuing basic grant access across user boundaries; advanced flags are blocked here
                if !basic_grant {
                    return Err(sec(format!(
                        "Provider {}/{} does not allow granting of advanced Uri permissions (uri {})",
                        pi.package, pi.name, grant_uri
                    )));
                }
            } else {
                return Err(sec(format!("Provider {}/{} does not allow granting of Uri permissions (uri {})", pi.package, pi.name, grant_uri)));
            }
        }

        // Third...  does the caller itself have permission to access this uri?
        if !self.check_holding_permissions(env, &pi, grant_uri, calling_uid, mode_flags) {
            // Require they hold a strong enough Uri permission
            if !self.check_uri_permission_locked(grant_uri, calling_uid, mode_flags) {
                if pi.read_permission.as_deref() == Some(PERM_MANAGE_DOCUMENTS) {
                    return Err(sec(format!(
                        "UID {calling_uid} does not have permission to {grant_uri}; you could obtain access using ACTION_OPEN_DOCUMENT or related APIs"
                    )));
                }
                return Err(sec(format!("UID {calling_uid} does not have permission to {grant_uri}")));
            }
        }
        Ok(target_uid)
    }

    /// `UriGrantsManagerInternal.checkGrantUriPermission(callingUid, targetPkg, uri, modeFlags, userId)`.
    pub fn check_grant_uri_permission_for(&self, env: &dyn UriEnv, calling_uid: i32, target_pkg: &str, uri: &Uri, mode_flags: i32, user_id: i32) -> Result<(i32, Vec<UriEffect>), UriError> {
        let mut e = Vec::new();
        let r = self.check_grant_uri_permission(env, &mut e, calling_uid, Some(target_pkg), &GrantUri::new(user_id, uri.clone(), mode_flags), mode_flags, -1)?;
        Ok((r, e))
    }

    /// `checkGrantUriPermission_ignoreNonSystem(callingUid, targetPkg, uri, modeFlags, userId)` (`IUriGrantsManager`): only
    /// system or `INTERACT_ACROSS_USERS_FULL` holders get an answer, others `INVALID_UID`.
    pub fn check_grant_uri_permission_ignore_non_system(&self, env: &dyn UriEnv, ipc_uid: i32, source_uid: i32, target_pkg: &str, uri: &Uri, mode_flags: i32, user_id: i32) -> Result<i32, UriError> {
        let privileged = ipc_uid == SYSTEM_UID || ipc_uid == ROOT_UID || env.check_component_permission(PERM_INTERACT_ACROSS_USERS_FULL, ipc_uid, -1, true);
        if !privileged {
            return Ok(INVALID_UID);
        }
        Ok(self.check_grant_uri_permission_for(env, source_uid, target_pkg, uri, mode_flags, user_id)?.0)
    }

    /// `checkGrantUriPermissionFromIntentUnlocked`: collects what an intent sent by `calling_uid` to `target_pkg` needs
    /// granted (its data and its clip data URIs, recursively through clip items' intents). `mode` is the intent's flags for
    /// the top call.
    #[allow(clippy::too_many_arguments)]
    pub fn check_grant_uri_permission_from_intent(
        &mut self,
        env: &dyn UriEnv,
        effects: &mut Vec<UriEffect>,
        intent: Option<&Intent>,
        calling_uid: i32,
        target_pkg: &str,
        target_user_id: i32,
        require_content_uri_permission_from_caller: Option<i32>,
        request_hash_code: Option<i32>,
    ) -> Result<Option<NeededUriGrants>, UriError> {
        let mode = intent.map_or(0, |i| i.flags);
        self.from_intent(env, effects, intent, calling_uid, target_pkg, mode, None, target_user_id, require_content_uri_permission_from_caller, request_hash_code)
    }

    #[allow(clippy::too_many_arguments)]
    fn from_intent(
        &mut self,
        env: &dyn UriEnv,
        effects: &mut Vec<UriEffect>,
        intent: Option<&Intent>,
        calling_uid: i32,
        target_pkg: &str,
        mode: i32,
        mut needed: Option<NeededUriGrants>,
        target_user_id: i32,
        require: Option<i32>,
        request_hash: Option<i32>,
    ) -> Result<Option<NeededUriGrants>, UriError> {
        let Some(intent) = intent else { return Ok(None) };
        // Default userId for uris in the intent (if they don't specify it themselves)
        let mut content_user_hint = intent.content_user_hint;
        if content_user_hint == USER_CURRENT {
            content_user_hint = user_id_of(calling_uid);
        }
        if FLAG_CONTENT_URI_PERMISSION_APIS {
            self.enforce_require_on_extra_stream(env, intent, content_user_hint, mode, calling_uid, require, request_hash)?;
        }
        let data = intent.data.as_ref();
        let clip = intent.clip_data.as_ref();
        if data.is_none() && clip.is_none() {
            return Ok(needed);
        }
        let mut target_uid = if let Some(n) = &needed {
            n.target_uid
        } else {
            match env.package_uid(target_pkg, target_user_id) {
                Some(u) => u,
                None => return Ok(None),
            }
        };
        if let Some(d) = data {
            let g = GrantUri::resolve(content_user_hint, d, mode);
            if FLAG_CONTENT_URI_PERMISSION_APIS {
                self.enforce_require(env, require, &g, calling_uid, request_hash)?;
            }
            target_uid = self.check_grant_uri_permission(env, effects, calling_uid, Some(target_pkg), &g, mode, target_uid)?;
            if target_uid > 0 {
                needed.get_or_insert_with(|| NeededUriGrants::new(target_pkg, target_uid, mode)).uris.insert(g);
            }
        }
        if let Some(clip) = clip {
            for item in &clip.items {
                if let Some(u) = &item.uri {
                    let g = GrantUri::resolve(content_user_hint, u, mode);
                    if FLAG_CONTENT_URI_PERMISSION_APIS {
                        self.enforce_require(env, require, &g, calling_uid, request_hash)?;
                    }
                    target_uid = self.check_grant_uri_permission(env, effects, calling_uid, Some(target_pkg), &g, mode, target_uid)?;
                    if target_uid > 0 {
                        needed.get_or_insert_with(|| NeededUriGrants::new(target_pkg, target_uid, mode)).uris.insert(g);
                    }
                } else if let Some(ci) = &item.intent {
                    let new_needed = self.from_intent(env, effects, Some(ci), calling_uid, target_pkg, mode, needed.clone(), target_user_id, require, request_hash)?;
                    if new_needed.is_some() {
                        needed = new_needed;
                    }
                }
            }
        }
        Ok(needed)
    }

    /// `enforceRequireContentUriPermissionFromCallerUnlocked`.
    fn enforce_require(&mut self, env: &dyn UriEnv, require: Option<i32>, g: &GrantUri, calling_uid: i32, request_hash: Option<i32>) -> Result<(), UriError> {
        let is_content = g.uri.scheme().as_deref() == Some("content");
        match require {
            Some(r) if r != CONTENT_URI_PERMISSION_NONE && is_content => {
                if !self.has_require(env, r, g, calling_uid) {
                    return Err(sec(format!(
                        "You can't launch this activity because you don't have the required {} access to {}",
                        required_content_uri_permission_to_short_string(r),
                        g.uri
                    )));
                }
                Ok(())
            }
            _ => {
                // tryAddingContentUriWithoutCallerReadPermissionWhenAttributeIsNone
                if require == Some(CONTENT_URI_PERMISSION_NONE) && is_content {
                    if let Some(h) = request_hash {
                        if !self.has_require(env, CONTENT_URI_PERMISSION_READ, g, calling_uid) {
                            self.launch_uris.entry(h).or_default().insert(g.uri.to_string());
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// `hasRequireContentUriPermissionFromCallerUnlocked`.
    fn has_require(&self, env: &dyn UriEnv, require: i32, g: &GrantUri, uid: i32) -> bool {
        let read = matches!(require, CONTENT_URI_PERMISSION_READ | CONTENT_URI_PERMISSION_READ_OR_WRITE | CONTENT_URI_PERMISSION_READ_AND_WRITE);
        let write = matches!(require, CONTENT_URI_PERMISSION_WRITE | CONTENT_URI_PERMISSION_READ_OR_WRITE | CONTENT_URI_PERMISSION_READ_AND_WRITE);
        let full = |mode: i32| self.check_content_uri_permission_full(env, g, uid, mode).unwrap_or(false);
        let read_met = !read || full(FLAG_GRANT_READ_URI_PERMISSION);
        let write_met = !write || full(FLAG_GRANT_WRITE_URI_PERMISSION);
        if require == CONTENT_URI_PERMISSION_READ_OR_WRITE { read_met || write_met } else { read_met && write_met }
    }

    /// `enforceRequireContentUriPermissionFromCallerOnIntentExtraStreamUnlocked`: `EXTRA_STREAM` (a Uri or a list of them).
    #[allow(clippy::too_many_arguments)]
    fn enforce_require_on_extra_stream(&mut self, env: &dyn UriEnv, intent: &Intent, hint: i32, mode: i32, calling_uid: i32, require: Option<i32>, request_hash: Option<i32>) -> Result<(), UriError> {
        for u in extra_stream_uris(intent) {
            let g = GrantUri::resolve(hint, &u, mode);
            self.enforce_require(env, require, &g, calling_uid, request_hash)?;
        }
        Ok(())
    }

    /// The content URIs that an activity launch without caller read permission passed (the statsd event of
    /// `notifyActivityLaunchRequestCompleted`); taken (and forgotten) per request.
    pub fn take_launch_content_uris(&mut self, request_hash: i32) -> Vec<String> {
        self.launch_uris.remove(&request_hash).map(|s| s.into_iter().collect()).unwrap_or_default()
    }

    /// `grantUriPermissionUnchecked(targetUid, targetPkg, grantUri, modeFlags, owner)`.
    pub fn grant_uri_permission_unchecked(&mut self, env: &dyn UriEnv, target_uid: i32, target_pkg: &str, grant_uri: &GrantUri, mode_flags: i32, owner: Option<OwnerId>) -> Vec<UriEffect> {
        let mut effects = Vec::new();
        if !is_access_uri_mode(mode_flags) {
            return effects;
        }
        // Unchecked call, passing the system's uid as the calling uid to the provider lookup
        let Some(pi) = Self::provider_for(env, grant_uri, SYSTEM_UID) else { return effects };
        let k: PermKey = (target_uid, grant_uri.clone());
        self.find_or_create(&pi.package, target_pkg, target_uid, grant_uri);
        self.grant_modes(&k, mode_flags, owner);
        effects.push(UriEffect::GrantImplicitAccess {
            target_user_id: user_id_of(target_uid),
            target_app_id: app_id(target_uid),
            provider_uid: pi.uid,
            direct: false,
            retain_on_update: mode_flags & FLAG_GRANT_PERSISTABLE_URI_PERMISSION != 0,
        });
        effects
    }

    /// `grantUriPermissionUncheckedFromIntent(needed, owner)`.
    pub fn grant_unchecked_from_intent(&mut self, env: &dyn UriEnv, needed: Option<&NeededUriGrants>, owner: Option<OwnerId>) -> Vec<UriEffect> {
        let mut effects = Vec::new();
        let Some(n) = needed else { return effects };
        for g in &n.uris {
            effects.extend(self.grant_uri_permission_unchecked(env, n.target_uid, &n.target_pkg, g, n.flags, owner));
        }
        effects
    }

    /// `grantUriPermissionUnlocked(callingUid, targetPkg, grantUri, modeFlags, owner, targetUserId)`.
    pub fn grant_uri_permission_unlocked(&mut self, env: &dyn UriEnv, calling_uid: i32, target_pkg: &str, grant_uri: &GrantUri, mode_flags: i32, owner: Option<OwnerId>, target_user_id: i32) -> Result<Vec<UriEffect>, UriError> {
        let mut effects = Vec::new();
        let target_uid = env.package_uid(target_pkg, target_user_id).unwrap_or(-1);
        let t = self.check_grant_uri_permission(env, &mut effects, calling_uid, Some(target_pkg), grant_uri, mode_flags, target_uid)?;
        if t < 0 {
            return Ok(effects);
        }
        effects.extend(self.grant_uri_permission_unchecked(env, t, target_pkg, grant_uri, mode_flags, owner));
        Ok(effects)
    }

    /// `grantUriPermissionFromOwner(token, fromUid, targetPkg, uri, mode, sourceUserId, targetUserId)` (`IUriGrantsManager`).
    /// `ipc_uid` is the binder caller; `target_user_id` has been through `handleIncomingUser` by the adapter.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_uri_permission_from_owner(
        &mut self,
        env: &dyn UriEnv,
        ipc_uid: i32,
        owner: OwnerId,
        from_uid: i32,
        target_pkg: Option<&str>,
        uri: Option<&Uri>,
        mode_flags: i32,
        source_user_id: i32,
        target_user_id: i32,
        system_uid: i32,
    ) -> Result<Vec<UriEffect>, UriError> {
        if !self.owners.contains_key(&owner) {
            return Err(UriError::IllegalArgument(format!("Unknown owner: {}", owner.0)));
        }
        if from_uid != ipc_uid && ipc_uid != system_uid {
            // Only system code can grant URI permissions on behalf of other users.
            return Err(sec("nice try".into()));
        }
        let Some(target_pkg) = target_pkg else { return Err(UriError::IllegalArgument("null target".into())) };
        let Some(uri) = uri else { return Err(UriError::IllegalArgument("null uri".into())) };
        self.grant_uri_permission_unlocked(env, from_uid, target_pkg, &GrantUri::new(source_user_id, uri.clone(), mode_flags), mode_flags, Some(owner), target_user_id)
    }

    /// `ActivityManagerService.grantUriPermission(caller, targetPkg, uri, modeFlags, userId)` for the app `calling_uid`
    /// (the adapter has found the calling app's process; none = `SecurityException("Unable to find app for caller ...")`).
    pub fn grant_uri_permission(&mut self, env: &dyn UriEnv, calling_uid: i32, target_pkg: Option<&str>, uri: &Uri, mode_flags: i32, user_id: i32) -> Result<Vec<UriEffect>, UriError> {
        let Some(target_pkg) = target_pkg else { return Err(UriError::IllegalArgument("null target".into())) };
        let calling_user = user_id_of(calling_uid);
        if env.filter_app_access_package(target_pkg, calling_uid, calling_user) {
            return Ok(Vec::new());
        }
        let allowed = FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_WRITE_URI_PERMISSION | FLAG_GRANT_PERSISTABLE_URI_PERMISSION | FLAG_GRANT_PREFIX_URI_PERMISSION;
        check_flags_argument(mode_flags, allowed)?;
        let mut intent = Intent::new();
        intent.data = Some(maybe_add_user_id(uri, user_id));
        intent.flags = mode_flags;
        let mut effects = Vec::new();
        let needed = self.check_grant_uri_permission_from_intent(env, &mut effects, Some(&intent), calling_uid, target_pkg, calling_user, None, None)?;
        effects.extend(self.grant_unchecked_from_intent(env, needed.as_ref(), None));
        Ok(effects)
    }

    // ---- revoking ----

    /// `ActivityManagerService.revokeUriPermission(caller, targetPackage, uri, modeFlags, userId)` + `UriGrantsManager.revoke`.
    pub fn revoke_uri_permission(&mut self, env: &dyn UriEnv, calling_uid: i32, target_package: Option<&str>, uri: Option<&Uri>, mode_flags: i32, user_id: i32) -> Vec<UriEffect> {
        let Some(uri) = uri else { return Vec::new() };
        if !is_access_uri_mode(mode_flags) {
            return Vec::new();
        }
        let g = GrantUri::new(user_id, uri.clone(), mode_flags);
        // AMS: the provider must exist; UGMS.revokeUriPermission: and be visible to the caller
        if Self::provider_for(env, &g, SYSTEM_UID).is_none() {
            return Vec::new();
        }
        let Some(pi) = Self::provider_for(env, &g, calling_uid) else { return Vec::new() };
        let caller_holds = self.check_holding_permissions(env, &pi, &g, calling_uid, mode_flags);
        self.revoke_locked(target_package, calling_uid, &g, mode_flags, caller_holds)
    }

    /// `revokeUriPermissionLocked`.
    fn revoke_locked(&mut self, target_package: Option<&str>, calling_uid: i32, g: &GrantUri, mode_flags: i32, caller_holds: bool) -> Vec<UriEffect> {
        let mut persist_changed = false;
        if !caller_holds {
            // If they don't have direct access to the URI, then revoke any ownerless URI permissions granted to them.
            let keys: Vec<PermKey> = match self.perms.get(&calling_uid) {
                Some(m) => m.keys().rev().map(|k| (calling_uid, k.clone())).collect(),
                None => return Vec::new(),
            };
            for k in keys {
                let ok = self.perms.get(&k.0).and_then(|m| m.get(&k.1)).is_some_and(|p| {
                    target_package.is_none_or(|t| t == p.target_pkg) && p.uri.source_user_id == g.source_user_id && p.uri.uri.is_path_prefix_match(&g.uri)
                });
                if !ok {
                    continue;
                }
                persist_changed |= self.revoke_modes(&k, mode_flags | FLAG_GRANT_PERSISTABLE_URI_PERMISSION, false);
                self.remove_if_needed(&k);
            }
            return self.persist_effect(persist_changed);
        }
        // Go through all of the permissions and remove any that match.
        let uids: Vec<i32> = self.perms.keys().rev().copied().collect();
        for uid in uids {
            let keys: Vec<PermKey> = self.perms.get(&uid).map(|m| m.keys().rev().map(|k| (uid, k.clone())).collect()).unwrap_or_default();
            for k in keys {
                let ok = self.perms.get(&k.0).and_then(|m| m.get(&k.1)).is_some_and(|p| {
                    target_package.is_none_or(|t| t == p.target_pkg) && p.uri.source_user_id == g.source_user_id && p.uri.uri.is_path_prefix_match(&g.uri)
                });
                if !ok {
                    continue;
                }
                persist_changed |= self.revoke_modes(&k, mode_flags | FLAG_GRANT_PERSISTABLE_URI_PERMISSION, target_package.is_none());
                self.remove_if_needed(&k);
            }
        }
        self.persist_effect(persist_changed)
    }

    fn persist_effect(&mut self, changed: bool) -> Vec<UriEffect> {
        if changed {
            self.dirty = true;
            vec![UriEffect::SchedulePersist]
        } else {
            Vec::new()
        }
    }

    /// `removeUriPermissionsForPackageLocked(packageName, userHandle, persistable, targetOnly)`.
    pub fn remove_for_package(&mut self, package: Option<&str>, user: i32, persistable: bool, target_only: bool) -> Result<Vec<UriEffect>, UriError> {
        if user == USER_ALL && package.is_none() {
            return Err(UriError::IllegalArgument("Must narrow by either package or user".into()));
        }
        let mut persist_changed = false;
        let uids: Vec<i32> = self.perms.keys().copied().collect();
        for uid in uids {
            if !(user == USER_ALL || user == user_id_of(uid)) {
                continue;
            }
            let keys: Vec<PermKey> = self.perms.get(&uid).map(|m| m.keys().map(|k| (uid, k.clone())).collect()).unwrap_or_default();
            for k in keys {
                let Some(p) = self.perms.get(&k.0).and_then(|m| m.get(&k.1)) else { continue };
                let matches = match package {
                    None => true,
                    Some(pkg) => (!target_only && p.source_pkg == pkg) || p.target_pkg == pkg,
                };
                if !matches {
                    continue;
                }
                // ignore grants associated with DownloadManager so we don't have to immediately launch it to regrant
                if k.1.uri.authority().as_deref() == Some("downloads") && !persistable {
                    continue;
                }
                persist_changed |= self.revoke_modes(&k, if persistable { !0 } else { !FLAG_GRANT_PERSISTABLE_URI_PERMISSION }, true);
                // Only remove when no modes remain; any persisted grants will keep this alive.
                self.remove_if_needed(&k);
            }
        }
        Ok(self.persist_effect(persist_changed))
    }

    /// `clearGrantedUriPermissions(packageName, userId)`: everything granted TO the package (persisted included).
    pub fn clear_granted_uri_permissions(&mut self, package: &str, user: i32) -> Result<Vec<UriEffect>, UriError> {
        self.remove_for_package(Some(package), user, true, true)
    }

    // ---- persistable grants ----

    /// Resolves who a persistable operation is for: `toPackage` (needs `FORCE_PERSISTABLE_URI_PERMISSIONS`, checked by the
    /// adapter) or the caller.
    fn persist_uid(env: &dyn UriEnv, to_package: Option<&str>, user_id: i32, calling_uid: i32) -> i32 {
        match to_package {
            Some(p) => env.package_uid(p, user_id).unwrap_or(-1),
            None => calling_uid,
        }
    }

    /// `takePersistableUriPermission(uri, modeFlags, toPackage, userId)`.
    #[allow(clippy::too_many_arguments)]
    pub fn take_persistable_uri_permission(&mut self, env: &dyn UriEnv, calling_uid: i32, uri: &Uri, mode_flags: i32, to_package: Option<&str>, user_id: i32, now_ms: i64) -> Result<Vec<UriEffect>, UriError> {
        let uid = Self::persist_uid(env, to_package, user_id, calling_uid);
        check_flags_argument(mode_flags, RW)?;
        let exact_key: PermKey = (uid, GrantUri::new(user_id, uri.clone(), 0));
        let prefix_key: PermKey = (uid, GrantUri::new(user_id, uri.clone(), FLAG_GRANT_PREFIX_URI_PERMISSION));
        let valid = |this: &UriGrants, k: &PermKey| this.find(k.0, &k.1).is_some_and(|p| mode_flags & p.persistable_mode_flags == mode_flags);
        let exact_valid = valid(self, &exact_key);
        let prefix_valid = valid(self, &prefix_key);
        if !(exact_valid || prefix_valid) {
            return Err(sec(format!("No persistable permission grants found for UID {uid} and Uri {uri}")));
        }
        let mut changed = false;
        if exact_valid {
            changed |= self.perm_mut(&exact_key).unwrap().take_persistable_modes(mode_flags, now_ms);
        }
        if prefix_valid {
            changed |= self.perm_mut(&prefix_key).unwrap().take_persistable_modes(mode_flags, now_ms);
        }
        changed |= self.maybe_prune_persisted(uid);
        Ok(self.persist_effect(changed))
    }

    /// `releasePersistableUriPermission(uri, modeFlags, toPackage, userId)`.
    #[allow(clippy::too_many_arguments)]
    pub fn release_persistable_uri_permission(&mut self, env: &dyn UriEnv, calling_uid: i32, uri: &Uri, mode_flags: i32, to_package: Option<&str>, user_id: i32) -> Result<Vec<UriEffect>, UriError> {
        let uid = Self::persist_uid(env, to_package, user_id, calling_uid);
        check_flags_argument(mode_flags, RW)?;
        let exact_key: PermKey = (uid, GrantUri::new(user_id, uri.clone(), 0));
        let prefix_key: PermKey = (uid, GrantUri::new(user_id, uri.clone(), FLAG_GRANT_PREFIX_URI_PERMISSION));
        let have_exact = self.find(exact_key.0, &exact_key.1).is_some();
        let have_prefix = self.find(prefix_key.0, &prefix_key.1).is_some();
        if !have_exact && !have_prefix && to_package.is_none() {
            return Err(sec(format!("No permission grants found for UID {uid} and Uri {uri}")));
        }
        let mut changed = false;
        if have_exact {
            changed |= self.perm_mut(&exact_key).unwrap().release_persistable_modes(mode_flags);
            self.remove_if_needed(&exact_key);
        }
        if have_prefix {
            changed |= self.perm_mut(&prefix_key).unwrap().release_persistable_modes(mode_flags);
            self.remove_if_needed(&prefix_key);
        }
        Ok(self.persist_effect(changed))
    }

    /// `maybePrunePersistedUriGrantsLocked(uid)`: keep at most 512 persisted grants per uid (the oldest are released).
    fn maybe_prune_persisted(&mut self, uid: i32) -> bool {
        let Some(perms) = self.perms.get(&uid) else { return false };
        if perms.len() < MAX_PERSISTED_URI_GRANTS {
            return false;
        }
        let mut persisted: Vec<(i64, GrantUri)> = perms.values().filter(|p| p.persisted_mode_flags != 0).map(|p| (p.persisted_create_time, p.uri.clone())).collect();
        if persisted.len() <= MAX_PERSISTED_URI_GRANTS {
            return false;
        }
        let trim = persisted.len() - MAX_PERSISTED_URI_GRANTS;
        persisted.sort_by_key(|(t, _)| *t);
        for (_, g) in persisted.into_iter().take(trim) {
            let k = (uid, g);
            if let Some(p) = self.perm_mut(&k) {
                p.release_persistable_modes(!0);
            }
            self.remove_if_needed(&k);
        }
        true
    }

    // ---- queries (IUriGrantsManager) ----

    /// `getUriPermissions(packageName, incoming, persistedOnly)`: `incoming` = what was granted TO the calling app,
    /// otherwise what the app's provider granted to others.
    pub fn get_uri_permissions(&self, env: &dyn UriEnv, calling_uid: i32, package_name: Option<&str>, incoming: bool, persisted_only: bool) -> Result<Vec<UriPermissionInfo>, UriError> {
        let Some(package_name) = package_name else { return Err(UriError::NullPointer("packageName".into())) };
        let package_uid = env.package_uid(package_name, user_id_of(calling_uid));
        if package_uid != Some(calling_uid) {
            return Err(sec(format!("Package {package_name} does not belong to calling UID {calling_uid}")));
        }
        let mut out = Vec::new();
        let mut push = |p: &UriPermission| out.push(UriPermissionInfo { uri: p.uri.uri.clone(), mode_flags: p.persisted_mode_flags, persisted_time: p.persisted_create_time });
        if incoming {
            if let Some(perms) = self.perms.get(&calling_uid) {
                for p in perms.values() {
                    if p.target_pkg == package_name && (!persisted_only || p.persisted_mode_flags != 0) {
                        push(p);
                    }
                }
            }
        } else {
            for perms in self.perms.values() {
                for p in perms.values() {
                    if p.source_pkg == package_name && (!persisted_only || p.persisted_mode_flags != 0) {
                        push(p);
                    }
                }
            }
        }
        Ok(out)
    }

    /// `getGrantedUriPermissions(packageName, userId)`: the persisted grants TO a package (all packages when `None`) of a
    /// user (the adapter enforced `GET_APP_GRANTED_URI_PERMISSIONS`).
    pub fn get_granted_uri_permissions(&self, package_name: Option<&str>, user_id: i32) -> Vec<GrantedUriPermission> {
        let mut out = Vec::new();
        for perms in self.perms.values() {
            for p in perms.values() {
                if package_name.is_none_or(|n| n == p.target_pkg) && p.target_user_id == user_id && p.persisted_mode_flags != 0 {
                    out.push(GrantedUriPermission { uri: p.uri.uri.clone(), package_name: Some(p.target_pkg.clone()) });
                }
            }
        }
        out
    }
}

/// `Preconditions.checkFlagsArgument(requestedFlags, allowedFlags)`.
pub fn check_flags_argument(requested: i32, allowed: i32) -> Result<(), UriError> {
    if requested & allowed != requested {
        return Err(UriError::IllegalArgument(format!("Requested flags 0x{requested:x}, but only 0x{allowed:x} are allowed")));
    }
    Ok(())
}

/// `ActivityInfo.requiredContentUriPermissionToShortString`.
pub fn required_content_uri_permission_to_short_string(p: i32) -> String {
    match p {
        CONTENT_URI_PERMISSION_NONE => "none".into(),
        CONTENT_URI_PERMISSION_READ => "read".into(),
        CONTENT_URI_PERMISSION_WRITE => "write".into(),
        CONTENT_URI_PERMISSION_READ_OR_WRITE => "read or write".into(),
        CONTENT_URI_PERMISSION_READ_AND_WRITE => "read and write".into(),
        n => format!("unknown={n}"),
    }
}

/// The URIs in `EXTRA_STREAM` of an intent: a single `Uri` and/or a list of them (a malformed value is skipped, as
/// `BadParcelableException` is in Java).
pub fn extra_stream_uris(intent: &Intent) -> Vec<Uri> {
    let mut out = Vec::new();
    let Some(b) = &intent.extras else { return out };
    let Some(v) = b.get(EXTRA_STREAM) else { return out };
    fn one(v: &Value, out: &mut Vec<Uri>) {
        if let Value::Parcelable(pv) = v {
            if pv.class_name.starts_with("android.net.Uri") {
                if let rbabi_intent::Payload::Bytes(bytes) = &pv.payload {
                    let mut p = rbbinder::Parcel::from_bytes(bytes.clone());
                    if let Ok(Some(u)) = Uri::read_nullable(&mut p) {
                        out.push(u);
                    }
                }
            }
        }
    }
    match v {
        Value::List(items) => items.iter().for_each(|i| one(i, &mut out)),
        other => one(other, &mut out),
    }
    out
}

/// `Bundle.putParcelable(key, uri)` for a Uri (what `Intent.putExtra(EXTRA_STREAM, uri)` stores).
pub fn put_uri_extra(intent: &mut Intent, key: &str, uri: &Uri) {
    let mut p = rbbinder::Parcel::new();
    rbbinder::Parcelable::write_to_parcel(uri, &mut p);
    if let Ok(pv) = rbabi_intent::ParcelableValue::from_bytes(uri.class_name(), p.data().to_vec()) {
        intent.extras_mut().put_parcelable_value(key, pv);
    }
}
