//! The UriGrantsManager core: URI permission grants, owners, persistable grants, and the provider-side rules.
//!
//! Reference (Android 16 QPR2): `services/core/java/com/android/server/uri/{UriGrantsManagerService, UriPermission, GrantUri,
//! UriPermissionOwner, NeededUriGrants}.java`, `ActivityManagerService.{grantUriPermission, revokeUriPermission,
//! checkUriPermission, checkContentUriPermissionFull, checkUriPermissions}`, `core/java/android/app/IUriGrantsManager.aidl`,
//! `ContentProvider.{getUserIdFromUri, getUriWithoutUserId, maybeAddUserId}`.
//!
//! * [`GrantUri`], [`UriPermission`] (per target uid and URI, with `owned`/`global`/`persistable`/`persisted` mode sets),
//!   [`OwnerId`] (`UriPermissionOwner`: grants that die with an activity/service/drag), [`NeededUriGrants`].
//! * [`UriGrants`]: the table and every rule. The outside world is [`UriEnv`] ([`ProviderLookup`] + [`PermissionChecker`]);
//!   effects come back as [`UriEffect`]s; persistable grants are serialised through [`UriStore`].
//!
//! aconfig (read with `tools/android/aconfig.py get android/rootfs <flag>`): `android.security.content_uri_permission_apis`
//! is **ON** (the `requireContentUriPermissionFromCaller` enforcement is implemented, driven by the
//! `require_content_uri_permission_from_caller` argument of [`UriGrants::check_grant_uri_permission_from_intent`]).

mod grants;
mod persist;

pub use grants::*;
pub use persist::*;

use rbabi_intent::consts::*;
use rbabi_intent::{PatternMatcher, Uri};

pub use super::pi::PiError as UriError;
use super::consts::*;

// ---- GrantUri -------------------------------------------------------------------------------------------------------

/// `GrantUri`: a URI, the user it is resolved in, and whether it is a path-prefix grant.
#[derive(Clone, Debug)]
pub struct GrantUri {
    pub source_user_id: i32,
    pub uri: Uri,
    pub prefix: bool,
    key: String,
}

impl GrantUri {
    /// `new GrantUri(sourceUserId, uri, modeFlags)`; `prefix` comes from `FLAG_GRANT_PREFIX_URI_PERMISSION`.
    pub fn new(source_user_id: i32, uri: Uri, mode_flags: i32) -> GrantUri {
        let key = uri.to_string();
        GrantUri { source_user_id, uri, prefix: mode_flags & FLAG_GRANT_PREFIX_URI_PERMISSION != 0, key }
    }

    /// `GrantUri.resolve`: a content URI may carry its user (`10@authority`), which becomes the source user and is stripped.
    pub fn resolve(default_source_user: i32, uri: &Uri, mode_flags: i32) -> GrantUri {
        if uri.scheme().as_deref() == Some("content") {
            GrantUri::new(user_id_from_uri(uri, default_source_user), uri_without_user_id(uri), mode_flags)
        } else {
            GrantUri::new(default_source_user, uri.clone(), mode_flags)
        }
    }

    pub fn authority(&self) -> Option<String> {
        self.uri.authority()
    }
}

impl PartialEq for GrantUri {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key && self.source_user_id == o.source_user_id && self.prefix == o.prefix
    }
}
impl Eq for GrantUri {}
impl PartialOrd for GrantUri {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for GrantUri {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (&self.key, self.source_user_id, self.prefix).cmp(&(&o.key, o.source_user_id, o.prefix))
    }
}
impl std::hash::Hash for GrantUri {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.key.hash(h);
        self.source_user_id.hash(h);
        self.prefix.hash(h);
    }
}
impl std::fmt::Display for GrantUri {
    /// `GrantUri.toString()`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [user {}]", self.uri, self.source_user_id)?;
        if self.prefix {
            write!(f, " [prefix]")?;
        }
        Ok(())
    }
}

// ---- ContentProvider helpers ----------------------------------------------------------------------------------------

/// `ContentProvider.getUserIdFromAuthority(auth, default)`: `10@com.x` -> 10; a bad number -> `USER_NULL`.
pub fn user_id_from_authority(auth: Option<&str>, default: i32) -> i32 {
    let Some(a) = auth else { return default };
    match a.rfind('@') {
        None => default,
        Some(end) => a[..end].parse::<i32>().unwrap_or(USER_NULL),
    }
}

/// `ContentProvider.getUserIdFromUri(uri, default)`.
pub fn user_id_from_uri(uri: &Uri, default: i32) -> i32 {
    user_id_from_authority(uri.authority().as_deref(), default)
}

/// `ContentProvider.getAuthorityWithoutUserId`.
pub fn authority_without_user_id(auth: &str) -> String {
    match auth.rfind('@') {
        None => auth.to_string(),
        Some(e) => auth[e + 1..].to_string(),
    }
}

/// `ContentProvider.getUriWithoutUserId`.
pub fn uri_without_user_id(uri: &Uri) -> Uri {
    match uri.authority() {
        Some(a) if a.contains('@') => uri.build_upon().authority(&authority_without_user_id(&a)).build(),
        _ => uri.clone(),
    }
}

/// `ContentProvider.maybeAddUserId(uri, userId)`: a content URI without a user gets `userId@` unless `userId` is
/// `USER_CURRENT`.
pub fn maybe_add_user_id(uri: &Uri, user_id: i32) -> Uri {
    if user_id != USER_CURRENT && uri.scheme().as_deref() == Some("content") {
        let has_user = uri.user_info().is_some_and(|u| !u.is_empty());
        if !has_user {
            if let Some(ea) = uri.encoded_authority() {
                return uri.build_upon().encoded_authority(&format!("{user_id}@{ea}")).build();
            }
        }
    }
    uri.clone()
}

// ---- the provider model ---------------------------------------------------------------------------------------------

/// `PathPermission`: a path pattern with its own read/write permission.
#[derive(Clone, Debug)]
pub struct PathPermission {
    pub pattern: PatternMatcher,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
}

/// The parts of `ProviderInfo` the grant rules read (`GET_URI_PERMISSION_PATTERNS` included).
#[derive(Clone, Debug, Default)]
pub struct ProviderInfo {
    /// `authority`, `;`-separated for several.
    pub authority: String,
    pub package: String,
    pub name: String,
    /// `applicationInfo.uid`.
    pub uid: i32,
    pub exported: bool,
    /// `<provider android:grantUriPermissions>`.
    pub grant_uri_permissions: bool,
    /// `<grant-uri-permission>` patterns (non-empty replaces the boolean).
    pub uri_permission_patterns: Vec<PatternMatcher>,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
    pub path_permissions: Vec<PathPermission>,
    /// `android:forceUriPermissions`: the provider decides every access (`checkContentProviderUriPermission`).
    pub force_uri_permissions: bool,
}

impl ProviderInfo {
    /// `matchesProvider(uri, cpi)`: the URI's authority is one of the provider's.
    pub fn matches_authority(&self, authority: Option<&str>) -> bool {
        if !self.authority.contains(';') {
            return Some(self.authority.as_str()) == authority;
        }
        self.authority.split(';').any(|a| Some(a) == authority)
    }
}

/// `PackageManagerInternal.resolveContentProvider(authority, GET_URI_PERMISSION_PATTERNS | flags, userId, callingUid)` and
/// the package uid lookups.
pub trait ProviderLookup {
    /// The provider of `authority` for `user_id` as seen by `calling_uid` (`None`: unknown or not visible).
    fn resolve_content_provider(&self, authority: &str, user_id: i32, calling_uid: i32) -> Option<ProviderInfo>;
    /// `getPackageUid(package, flags, userId)`.
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32>;
}

/// The permission questions.
pub trait PermissionChecker {
    /// `PackageManager.checkUidPermission(permission, uid) == GRANTED`.
    fn check_uid_permission(&self, permission: &str, uid: i32) -> bool;
    /// `ActivityManager.checkComponentPermission(permission, uid, owningUid, exported) == GRANTED`.
    fn check_component_permission(&self, permission: &str, uid: i32, owning_uid: i32, exported: bool) -> bool;
    /// `ActivityManagerInternal.checkContentProviderUriPermission(uri, userId, uid, modeFlags) == GRANTED`: asks a provider
    /// that has `forceUriPermissions` (a call into the provider's process).
    fn check_provider_uri_permission(&self, uri: &Uri, provider_user_id: i32, uid: i32, mode_flags: i32) -> bool;
}

/// Everything the core asks about.
pub trait UriEnv: ProviderLookup + PermissionChecker {
    /// `PackageManagerInternal.filterAppAccess(packageName, callingUid, userId)`: `true` = `calling_uid` must not see it.
    fn filter_app_access_package(&self, _package: &str, _calling_uid: i32, _user_id: i32) -> bool {
        false
    }
    /// `PackageManagerInternal.filterAppAccess(uid, callingUid)`.
    fn filter_app_access_uid(&self, _uid: i32, _calling_uid: i32) -> bool {
        false
    }
}

/// Effects of grant operations, to execute in order.
#[derive(Clone, Debug, PartialEq)]
pub enum UriEffect {
    /// `PackageManagerInternal.grantImplicitAccess(targetUserId, null, targetAppId, providerUid, direct, retainOnUpdate)`:
    /// the target can now see the provider's package.
    GrantImplicitAccess { target_user_id: i32, target_app_id: i32, provider_uid: i32, direct: bool, retain_on_update: bool },
    /// `schedulePersistUriGrants`: persist the grants after the debounce (10 s in Android).
    SchedulePersist,
}

/// `NeededUriGrants`: what an activity/service start must grant its target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeededUriGrants {
    pub target_pkg: String,
    pub target_uid: i32,
    pub flags: i32,
    pub uris: std::collections::BTreeSet<GrantUri>,
}

impl NeededUriGrants {
    pub fn new(target_pkg: &str, target_uid: i32, flags: i32) -> Self {
        NeededUriGrants { target_pkg: target_pkg.to_string(), target_uid, flags, uris: Default::default() }
    }

    /// `merge`: only grants for the same target and flags merge (otherwise `wtf`, nothing is merged).
    pub fn merge(&mut self, other: Option<NeededUriGrants>) -> bool {
        let Some(o) = other else { return true };
        if self.target_pkg != o.target_pkg || self.target_uid != o.target_uid || self.flags != o.flags {
            return false;
        }
        self.uris.extend(o.uris);
        true
    }
}

/// `UriPermissionOwner`: an owner token; its grants go away with [`UriGrants::remove_owner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OwnerId(pub u64);

/// `android.content.UriPermission` (what `ContentResolver.getPersistedUriPermissions` returns).
#[derive(Clone, Debug, PartialEq)]
pub struct UriPermissionInfo {
    pub uri: Uri,
    pub mode_flags: i32,
    pub persisted_time: i64,
}

/// `android.app.GrantedUriPermission`.
#[derive(Clone, Debug, PartialEq)]
pub struct GrantedUriPermission {
    pub uri: Uri,
    pub package_name: Option<String>,
}

/// `UriPermission.INVALID_TIME`.
pub const INVALID_TIME: i64 = i64::MIN;
/// `UriGrantsManagerService.MAX_PERSISTED_URI_GRANTS`.
pub const MAX_PERSISTED_URI_GRANTS: usize = 512;
/// `ActivityInfo.CONTENT_URI_PERMISSION_*`.
pub const CONTENT_URI_PERMISSION_NONE: i32 = 0;
pub const CONTENT_URI_PERMISSION_READ: i32 = 1;
pub const CONTENT_URI_PERMISSION_WRITE: i32 = 2;
pub const CONTENT_URI_PERMISSION_READ_OR_WRITE: i32 = 3;
pub const CONTENT_URI_PERMISSION_READ_AND_WRITE: i32 = 4;

/// `UriPermission.STRENGTH_*`.
pub const STRENGTH_NONE: i32 = 0;
pub const STRENGTH_OWNED: i32 = 1;
pub const STRENGTH_GLOBAL: i32 = 2;
pub const STRENGTH_PERSISTABLE: i32 = 3;

pub(crate) const RW: i32 = FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_WRITE_URI_PERMISSION;
