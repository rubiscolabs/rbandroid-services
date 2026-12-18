//! `domain_verification` (`android.content.pm.verify.domain.IDomainVerificationManager`): `DomainVerificationService` of a device on which
//! nobody verifies app links (no verification agent runs, no `ACTION_DOMAINS_NEED_VERIFICATION` broadcast is sent), so every domain stays
//! `STATE_NO_RESPONSE` unless a caller that is allowed to says otherwise, and the user's per-domain selection is stored.
//!
//! Wire-exact to android16-qpr2 (`android/src/frameworks_base/services/core/java/com/android/server/pm/verify/domain/`): `DomainVerificationService`
//! (every method of the AIDL, the stub's `rethrow`: a missing package is `ServiceSpecificException(INTERNAL_ERROR_NAME_NOT_FOUND = 1)`),
//! `DomainVerificationEnforcer` (who may ask what: the exact permission checks and messages), `DomainVerificationCollector` (which hosts of a
//! manifest count: `autoVerify` filters with `CATEGORY_DEFAULT` + `handlesWebUris`, valid domain names only, the legacy rules below target
//! SDK 31), `DomainVerificationState` (state codes and their public `DomainVerificationInfo` mapping) and the parcel layouts of
//! `DomainVerificationInfo` / `DomainVerificationUserState` / `DomainOwner` / `DomainSet` (`DomainVerificationUtils.writeHostMap`).
//!
//! The data comes from the package manager (`DomainEnv`: every package with its manifest intent filters, user state and first install time);
//! the state the service owns (the package's domain-set id, per-domain verification states, per-user link-handling flag and selected hosts) is
//! attached lazily the first time a package is seen (the real service attaches in `addPackage`), re-synchronised with the manifest on every
//! call (`retainAll` of the declared domains, like `addPackage` does for a pending state) and persisted in `<data>/system/rbdomain.txt`.
//!
//! Not modelled: `SystemConfig.getLinkedApps` (none on this image), legacy `IntentFilterVerificationInfo` settings (nothing to migrate: no old
//! state), pre-verified domains from the installer, `setUriRelativeFilterGroups` (only the verification agent calls it, and no agent runs: it
//! checks the permission and the package, and the groups are not kept: `getUriRelativeFilterGroups` answers an empty `Bundle`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::{Parcel, Status};

use crate::domainface_data::DOMAIN;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "domain_verification";
pub const DESCRIPTOR: &str = "android.content.pm.verify.domain.IDomainVerificationManager";

/// `DomainVerificationState` (the internal codes).
pub mod state {
    pub const NO_RESPONSE: i32 = 0;
    pub const SUCCESS: i32 = 1;
    pub const APPROVED: i32 = 2;
    pub const DENIED: i32 = 3;
    pub const MIGRATED: i32 = 4;
    pub const RESTORED: i32 = 5;
    pub const LEGACY_FAILURE: i32 = 6;
    pub const SYS_CONFIG: i32 = 7;
    pub const PRE_VERIFIED: i32 = 8;
    pub const FIRST_VERIFIER_DEFINED: i32 = 0b100_0000_0000;

    pub fn is_verified(s: i32) -> bool {
        matches!(s, SUCCESS | APPROVED | MIGRATED | RESTORED | SYS_CONFIG | PRE_VERIFIED)
    }

    pub fn is_modifiable(s: i32) -> bool {
        match s {
            NO_RESPONSE | SUCCESS | MIGRATED | RESTORED | LEGACY_FAILURE | PRE_VERIFIED => true,
            APPROVED | DENIED | SYS_CONFIG => false,
            _ => s >= FIRST_VERIFIER_DEFINED,
        }
    }

    /// `DomainVerificationState.convertToInfoState`: what `DomainVerificationInfo` shows to the verification agent.
    pub fn to_info_state(s: i32) -> i32 {
        if s >= FIRST_VERIFIER_DEFINED {
            s
        } else if s == NO_RESPONSE {
            0
        } else if s == SUCCESS {
            1
        } else if !is_modifiable(s) {
            2 // STATE_UNMODIFIABLE
        } else if is_verified(s) {
            4 // STATE_MODIFIABLE_VERIFIED
        } else {
            3 // STATE_MODIFIABLE_UNVERIFIED
        }
    }
}

/// `DomainVerificationUserState.DOMAIN_STATE_*`.
pub const DOMAIN_STATE_NONE: i32 = 0;
pub const DOMAIN_STATE_SELECTED: i32 = 1;
pub const DOMAIN_STATE_VERIFIED: i32 = 2;

/// `DomainVerificationManager` result codes.
pub const STATUS_OK: i32 = 0;
pub const ERROR_DOMAIN_SET_ID_INVALID: i32 = 1;
pub const ERROR_UNKNOWN_DOMAIN: i32 = 2;
pub const ERROR_UNABLE_TO_APPROVE: i32 = 3;
pub const INTERNAL_ERROR_NAME_NOT_FOUND: i32 = 1;

/// `DomainVerificationManagerInternal.APPROVAL_LEVEL_*` (the ones that decide an owner).
const APPROVAL_NONE: i32 = 0;
const APPROVAL_SELECTION: i32 = 3;
const APPROVAL_VERIFIED: i32 = 4;

/// `DomainVerificationCollector.RESTRICT_DOMAINS` is enabled since this target SDK (S).
const RESTRICT_DOMAINS_SINCE_SDK: i32 = 31;
const MAX_DOMAINS_BYTE_SIZE: usize = 1024 * 1024;

const PERM_DOMAIN_AGENT: &str = "android.permission.DOMAIN_VERIFICATION_AGENT";
const PERM_LEGACY_AGENT: &str = "android.permission.INTENT_FILTER_VERIFICATION_AGENT";
const PERM_QUERY_ALL: &str = "android.permission.QUERY_ALL_PACKAGES";
const PERM_DUMP: &str = "android.permission.DUMP";
const PERM_ACROSS_USERS: &str = "android.permission.INTERACT_ACROSS_USERS";
const PERM_USER_SELECTION: &str = "android.permission.UPDATE_DOMAIN_VERIFICATION_USER_SELECTION";

const ACTION_VIEW: &str = "android.intent.action.VIEW";
const CATEGORY_DEFAULT: &str = "android.intent.category.DEFAULT";
const CATEGORY_BROWSABLE: &str = "android.intent.category.BROWSABLE";

// ================================================================================================================
// what the face needs to know about the package manager
// ================================================================================================================

/// The part of an `IntentFilter` the collector looks at. `hosts` are the filter's data authorities as `AuthorityEntry.getHost()` gives them
/// (a leading `*` is kept: `*.example.com`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub actions: Vec<String>,
    pub categories: Vec<String>,
    pub schemes: Vec<String>,
    pub hosts: Vec<String>,
    pub auto_verify: bool,
}

impl Filter {
    /// `IntentFilter.handlesWebUris(onlyWebSchemes)`.
    pub fn handles_web_uris(&self, only_web_schemes: bool) -> bool {
        if !self.actions.iter().any(|a| a == ACTION_VIEW) || !self.categories.iter().any(|c| c == CATEGORY_BROWSABLE) || self.schemes.is_empty() {
            return false;
        }
        for s in &self.schemes {
            let web = s == "http" || s == "https";
            if only_web_schemes {
                if !web {
                    return false;
                }
            } else if web {
                return true;
            }
        }
        only_web_schemes
    }

    /// `IntentFilter.needsVerification`.
    pub fn needs_verification(&self) -> bool {
        self.auto_verify && self.handles_web_uris(true)
    }

    fn has_default(&self) -> bool {
        self.categories.iter().any(|c| c == CATEGORY_DEFAULT)
    }
}

/// One package as the service sees it for one user (`PackageStateInternal` + `AndroidPackage`).
#[derive(Debug, Clone, Default)]
pub struct PkgInfo {
    pub name: String,
    pub uid: i32,
    /// Installed for the user, enabled (`PackageUserStateUtils.isPackageEnabled`), suspended.
    pub installed: bool,
    pub enabled: bool,
    pub suspended: bool,
    pub first_install_ms: i64,
    pub target_sdk: i32,
    /// The intent filters of every activity (and activity alias) of the manifest, in declaration order.
    pub filters: Vec<Filter>,
}

pub trait DomainEnv: Send + Sync {
    /// Every package that has a parsed manifest (`PackageStateInternal.getPkg() != null`), as it is for `user`.
    fn packages(&self, user: i32) -> Vec<PkgInfo>;
    fn user_exists(&self, user: i32) -> bool;
    /// `Context.checkPermission(permission, pid, uid) == PERMISSION_GRANTED` (root and system always pass).
    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool;
    /// `DomainVerificationProxy.isCallerVerifier`: the uid is the domain verification agent.
    fn is_verifier(&self, uid: i32) -> bool;
    /// `Callback.filterAppAccess`: the package is invisible to the caller (`AppsFilter`).
    fn filter_app_access(&self, package: &str, calling_uid: i32, user: i32) -> bool;
}

// ================================================================================================================
// host validity and collection (DomainVerificationCollector)
// ================================================================================================================

/// `Patterns.DOMAIN_NAME` with the optional `*.` prefix of `DOMAIN_NAME_WITH_WILDCARD`.
pub fn is_valid_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    let h = host.strip_prefix("*.").unwrap_or(host);
    is_ipv4(h) || is_host_name(h)
}

fn is_ipv4(s: &str) -> bool {
    // IP_ADDRESS_STRING: the first octet 1..255, the others 0..255, no leading zeros but the `[0-1][0-9]{2}` forms (e.g. 010)
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts.iter().enumerate().all(|(i, p)| {
            !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u32>().is_ok_and(|v| v <= 255) && (i != 0 || p.parse::<u32>().is_ok_and(|v| v >= 1)) && (p.len() < 3 || p.as_bytes()[0] <= b'2' || p.as_bytes()[0] == b'0')
        })
}

fn label_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || (c as u32 >= 0xA0 && !c.is_whitespace() && !matches!(c as u32, 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x3000))
}

fn is_host_name(s: &str) -> bool {
    let labels: Vec<&str> = s.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let (tld, rest) = labels.split_last().unwrap();
    for l in rest {
        let cs: Vec<char> = l.chars().collect();
        // IRI_LABEL: `[LABEL_CHAR](?:[LABEL_CHAR_\-]{0,61}[LABEL_CHAR])?`
        if cs.is_empty() || cs.len() > 63 || !label_char(cs[0]) || !label_char(*cs.last().unwrap()) || !cs.iter().all(|&c| label_char(c) || c == '_' || c == '-') {
            return false;
        }
    }
    // TLD: punycode `xn--[\w-]{0,58}\w` or 2..63 letters
    if let Some(p) = tld.strip_prefix("xn--") {
        let cs: Vec<char> = p.chars().collect();
        return !cs.is_empty() && cs.len() <= 59 && cs.iter().all(|&c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && (cs.last().unwrap().is_ascii_alphanumeric() || *cs.last().unwrap() == '_');
    }
    let n = tld.chars().count();
    (2..=63).contains(&n) && tld.chars().all(|c| c.is_ascii_alphabetic() || (label_char(c) && !c.is_ascii()))
}

fn byte_size_of(s: &str) -> usize {
    s.encode_utf16().count() * 2 + 12
}

/// `collectDomains(pkg, checkAutoVerify, valid)`: the hosts of the manifest, in declaration order without duplicates.
pub fn collect_domains(p: &PkgInfo, check_auto_verify: bool, valid: bool) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    let mut push = |host: &str, out: &mut Vec<String>| {
        total += byte_size_of(host);
        if seen.insert(host.to_string()) {
            out.push(host.to_string());
        }
        total < MAX_DOMAINS_BYTE_SIZE
    };
    if p.target_sdk >= RESTRICT_DOMAINS_SINCE_SDK || !check_auto_verify {
        // collectDomainsInternal (the legacy path without autoVerify asks for exactly this too)
        'f: for f in &p.filters {
            if check_auto_verify && !f.auto_verify {
                continue;
            }
            if !f.has_default() || !f.handles_web_uris(check_auto_verify) {
                continue;
            }
            for h in &f.hosts {
                if is_valid_host(h) == valid && !push(h, &mut out) {
                    break 'f;
                }
            }
        }
    } else {
        // collectDomainsLegacy: "all linked apps require auto verification even if they forget to mark their manifest"
        if !p.filters.iter().any(|f| f.needs_verification()) {
            return out;
        }
        'g: for f in &p.filters {
            if f.handles_web_uris(false) {
                for h in &f.hosts {
                    if is_valid_host(h) == valid && !push(h, &mut out) {
                        break 'g;
                    }
                }
            }
        }
    }
    out
}

// ================================================================================================================
// the service
// ================================================================================================================

#[derive(Debug, Clone, Copy)]
pub struct Caller {
    pub uid: i32,
    pub pid: i32,
}

impl Caller {
    fn user(&self) -> i32 {
        self.uid / 100_000
    }
    fn app_is_root_shell_system(&self) -> bool {
        matches!(self.uid, 0 | 2000 | 1000)
    }
}

/// What a call can throw (`rethrow` in `DomainVerificationManagerStub`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DvError {
    /// `NameNotFoundException`: sent as `ServiceSpecificException(INTERNAL_ERROR_NAME_NOT_FOUND)`.
    NameNotFound(String),
    Security(String),
    IllegalArgument(String),
}

impl From<DvError> for Status {
    fn from(e: DvError) -> Status {
        match e {
            DvError::NameNotFound(m) => Status::service_specific(INTERNAL_ERROR_NAME_NOT_FOUND, m),
            DvError::Security(m) => Status::security(m),
            DvError::IllegalArgument(m) => Status::illegal_argument(m),
        }
    }
}

type Res<T> = Result<T, DvError>;

fn unavailable(package: &str) -> DvError {
    DvError::NameNotFound(format!("Package {package} unavailable"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UserState {
    link_handling_allowed: bool,
    hosts: BTreeSet<String>,
}

impl UserState {
    fn new() -> UserState {
        UserState { link_handling_allowed: true, hosts: BTreeSet::new() }
    }
}

/// `DomainVerificationPkgState`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PkgState {
    id: String,
    has_auto_verify_domains: bool,
    states: BTreeMap<String, i32>,
    users: BTreeMap<i32, UserState>,
}

#[derive(Default)]
struct Inner {
    attached: BTreeMap<String, PkgState>,
    /// Whether the persisted file was read (it is read once, when the first package list is available).
    loaded: bool,
}

/// `DomainVerificationInfo` as the verification agent sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoOut {
    pub id: String,
    pub package: String,
    pub host_to_state: BTreeMap<String, i32>,
}

/// `DomainVerificationUserState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserStateOut {
    pub id: String,
    pub package: String,
    pub user: i32,
    pub link_handling_allowed: bool,
    pub host_to_state: BTreeMap<String, i32>,
}

pub struct DomainVerification {
    env: Arc<dyn DomainEnv>,
    inner: Mutex<Inner>,
    store: Option<PathBuf>,
    new_id: Box<dyn Fn() -> String + Send + Sync>,
}

impl DomainVerification {
    pub fn new(env: Arc<dyn DomainEnv>, store: Option<PathBuf>) -> DomainVerification {
        DomainVerification { env, inner: Mutex::new(Inner::default()), store, new_id: Box::new(random_uuid) }
    }

    pub fn with_id_generator(mut self, f: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.new_id = Box::new(f);
        self
    }

    // ---- permission checks (DomainVerificationEnforcer) --------------------------------------------------

    fn has(&self, c: Caller, perm: &str) -> bool {
        matches!(c.uid, 0 | 1000) || self.env.has_permission(c.uid, c.pid, perm)
    }

    /// `Context.enforcePermission(permission, pid, uid, message)`.
    fn enforce(&self, c: Caller, perm: &str, msg: &str) -> Res<()> {
        if self.has(c, perm) {
            Ok(())
        } else {
            Err(DvError::Security(format!("{msg}: Neither user {} nor current process has {perm}.", c.uid)))
        }
    }

    fn user_must_exist(&self, calling_user: i32, target_user: i32) -> Res<()> {
        if !self.env.user_exists(calling_user) {
            Err(DvError::Security(format!("User {calling_user} does not exist")))
        } else if !self.env.user_exists(target_user) {
            Err(DvError::Security(format!("User {target_user} does not exist")))
        } else {
            Ok(())
        }
    }

    /// `assertApprovedVerifier`.
    fn assert_approved_verifier(&self, c: Caller) -> Res<()> {
        if c.app_is_root_shell_system() {
            return Ok(());
        }
        let mut legacy = false;
        if !self.env.has_permission(c.uid, c.pid, PERM_DOMAIN_AGENT) {
            legacy = self.env.has_permission(c.uid, c.pid, PERM_LEGACY_AGENT);
            if !legacy {
                return Err(DvError::Security(format!("Caller {} does not hold {PERM_DOMAIN_AGENT}", c.uid)));
            }
        }
        if !legacy {
            self.enforce(c, PERM_QUERY_ALL, &format!("Caller {} does not hold {PERM_QUERY_ALL}", c.uid))?;
        }
        if !self.env.is_verifier(c.uid) {
            return Err(DvError::Security(format!("Caller {} is not the approved domain verification agent", c.uid)));
        }
        Ok(())
    }

    /// `assertApprovedQuerent`.
    fn assert_approved_querent(&self, c: Caller) -> Res<()> {
        if c.app_is_root_shell_system() {
            return Ok(());
        }
        if !self.env.is_verifier(c.uid) {
            return self.enforce(c, PERM_DUMP, &format!("Caller {} is not allowed to query domain verification state", c.uid));
        }
        self.enforce(c, PERM_QUERY_ALL, &format!("Caller {} does not hold {PERM_QUERY_ALL}", c.uid))
    }

    /// `assertApprovedUserStateQuerent`: whether the package is visible to the caller.
    fn assert_user_state_querent(&self, c: Caller, package: &str, target_user: i32) -> Res<bool> {
        if c.user() != target_user {
            self.enforce(c, PERM_ACROSS_USERS, "Caller is not allowed to edit other users")?;
        }
        self.user_must_exist(c.user(), target_user)?;
        Ok(!self.env.filter_app_access(package, c.uid, target_user))
    }

    /// `assertApprovedUserSelector` (`package` is `None` when the visibility is checked later).
    fn assert_user_selector(&self, c: Caller, package: Option<&str>, target_user: i32) -> Res<bool> {
        if c.user() != target_user {
            self.enforce(c, PERM_ACROSS_USERS, "Caller is not allowed to edit other users")?;
        }
        self.enforce(c, PERM_USER_SELECTION, "Caller is not allowed to edit user selections")?;
        self.user_must_exist(c.user(), target_user)?;
        match package {
            None => Ok(true),
            Some(p) => Ok(!self.env.filter_app_access(p, c.uid, target_user)),
        }
    }

    /// `assertOwnerQuerent`.
    fn assert_owner_querent(&self, c: Caller, target_user: i32) -> Res<()> {
        if c.user() != target_user {
            self.enforce(c, PERM_ACROSS_USERS, "Caller is not allowed to query other users")?;
        }
        self.enforce(c, PERM_QUERY_ALL, &format!("Caller {} does not hold {PERM_QUERY_ALL}", c.uid))?;
        self.enforce(c, PERM_USER_SELECTION, "Caller is not allowed to query user selections")?;
        self.user_must_exist(c.user(), target_user)
    }

    // ---- the attached states ----------------------------------------------------------------------------

    /// Attaches the packages the manager knows (`addPackage`) and drops the ones it forgot (`clearPackage`), then keeps every state inside
    /// what the manifest declares today (`retainAll` of the auto-verify domains, `retainHosts` of the web domains). `user` is the user whose
    /// package list is used (user 0's is the one that decides which packages exist).
    fn sync(&self, inner: &mut Inner, pkgs: &[PkgInfo]) {
        if !inner.loaded {
            inner.loaded = true;
            if let Some(path) = &self.store {
                if let Ok(text) = std::fs::read_to_string(path) {
                    inner.attached = parse_store(&text);
                }
            }
        }
        inner.attached.retain(|name, _| pkgs.iter().any(|p| &p.name == name));
        for p in pkgs {
            let av: BTreeSet<String> = collect_domains(p, true, true).into_iter().collect();
            let web: BTreeSet<String> = collect_domains(p, false, true).into_iter().collect();
            let st = inner.attached.entry(p.name.clone()).or_insert_with(|| PkgState { id: (self.new_id)(), has_auto_verify_domains: false, states: BTreeMap::new(), users: BTreeMap::new() });
            st.has_auto_verify_domains = !av.is_empty();
            st.states.retain(|h, _| av.contains(h));
            for u in st.users.values_mut() {
                u.hosts.retain(|h| web.contains(h));
            }
        }
    }

    fn snapshot(&self, user: i32) -> Vec<PkgInfo> {
        self.env.packages(user)
    }

    fn save(&self, inner: &Inner) {
        if let Some(path) = &self.store {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, serialize_store(&inner.attached)).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    /// `approvalLevelForDomain(pkgSetting, host, includeNegative = false, ...)` for the levels that matter here.
    fn approval_level(&self, p: &PkgInfo, st: Option<&PkgState>, host: &str, user: i32) -> i32 {
        if !p.installed || !p.enabled || p.suspended {
            return APPROVAL_NONE;
        }
        let Some(st) = st else { return APPROVAL_NONE };
        let us = st.users.get(&user);
        if let Some(u) = us {
            if !u.link_handling_allowed {
                return APPROVAL_NONE;
            }
        }
        if st.states.get(host).is_some_and(|s| state::is_verified(*s)) {
            return APPROVAL_VERIFIED;
        }
        for (d, s) in &st.states {
            if state::is_verified(*s) && d.starts_with("*.") && host.ends_with(&d[2..]) {
                return APPROVAL_VERIFIED;
            }
        }
        let Some(u) = us else { return APPROVAL_NONE };
        if u.hosts.contains(host) || u.hosts.iter().any(|d| d.starts_with("*.") && host.ends_with(&d[2..])) {
            return APPROVAL_SELECTION;
        }
        APPROVAL_NONE
    }

    /// `getApprovedPackagesLocked(domain, userId, minimumApproval, snapshot)` (minimum above NONE: no negative levels): the packages at the
    /// highest approval level, narrowed to the latest installed, and that level.
    fn approved_packages(&self, inner: &Inner, pkgs: &[PkgInfo], domain: &str, user: i32, minimum: i32) -> (Vec<String>, i32) {
        let mut highest = minimum;
        let mut approved: Vec<&PkgInfo> = vec![];
        for (name, st) in &inner.attached {
            let Some(p) = pkgs.iter().find(|p| &p.name == name) else { continue };
            let level = self.approval_level(p, Some(st), domain, user);
            if level < minimum {
                continue;
            }
            if level > highest {
                approved.clear();
                approved.push(p);
                highest = level;
            } else if level == highest {
                approved.push(p);
            }
        }
        if approved.is_empty() {
            return (vec![], APPROVAL_NONE);
        }
        let mut latest = i64::MIN;
        let mut out: Vec<String> = vec![];
        for p in approved {
            if p.first_install_ms > latest {
                latest = p.first_install_ms;
                out.clear();
                out.push(p.name.clone());
            } else if p.first_install_ms == latest {
                out.push(p.name.clone());
            }
        }
        (out, highest)
    }

    // ---- IDomainVerificationManager ---------------------------------------------------------------------

    /// `queryValidVerificationPackageNames`.
    pub fn query_valid_verification_package_names(&self, c: Caller) -> Res<Vec<String>> {
        self.assert_approved_verifier(c)?;
        let pkgs = self.snapshot(0);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        Ok(g.attached.iter().filter(|(_, s)| s.has_auto_verify_domains).map(|(n, _)| n.clone()).collect())
    }

    /// `getDomainVerificationInfo`.
    pub fn get_domain_verification_info(&self, c: Caller, package: &str) -> Res<Option<InfoOut>> {
        self.assert_approved_querent(c)?;
        let pkgs = self.snapshot(0);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        let Some(p) = pkgs.iter().find(|p| p.name == package) else { return Err(unavailable(package)) };
        let Some(st) = g.attached.get(package) else { return Ok(None) };
        let domains = collect_domains(p, true, true);
        if domains.is_empty() {
            return Ok(None);
        }
        let mut map: BTreeMap<String, i32> = st.states.iter().map(|(h, s)| (h.clone(), *s)).collect();
        for d in domains {
            map.entry(d).or_insert(state::NO_RESPONSE);
        }
        for v in map.values_mut() {
            *v = state::to_info_state(*v);
        }
        Ok(Some(InfoOut { id: st.id.clone(), package: package.to_string(), host_to_state: map }))
    }

    /// `getDomainVerificationUserState`.
    pub fn get_domain_verification_user_state(&self, c: Caller, package: &str, user: i32) -> Res<Option<UserStateOut>> {
        if !self.assert_user_state_querent(c, package, user)? {
            return Err(unavailable(package));
        }
        let pkgs = self.snapshot(user);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        let Some(p) = pkgs.iter().find(|p| p.name == package) else { return Err(unavailable(package)) };
        let Some(st) = g.attached.get(package) else { return Ok(None) };
        let us = st.users.get(&user);
        let mut domains = BTreeMap::new();
        for host in collect_domains(p, false, true) {
            let ds = if st.states.get(&host).is_some_and(|s| state::is_verified(*s)) {
                DOMAIN_STATE_VERIFIED
            } else if us.is_some_and(|u| u.hosts.contains(&host)) {
                DOMAIN_STATE_SELECTED
            } else {
                DOMAIN_STATE_NONE
            };
            domains.insert(host, ds);
        }
        Ok(Some(UserStateOut { id: st.id.clone(), package: package.to_string(), user, link_handling_allowed: us.map(|u| u.link_handling_allowed).unwrap_or(true), host_to_state: domains }))
    }

    /// `getOwnersForDomain`: `(package, overrideable)` ascending by approval level, then first install time and name.
    pub fn get_owners_for_domain(&self, c: Caller, domain: &str, user: i32) -> Res<Vec<(String, bool)>> {
        self.assert_owner_querent(c, user)?;
        let pkgs = self.snapshot(user);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        let mut by_level: BTreeMap<i32, Vec<&PkgInfo>> = BTreeMap::new();
        for (name, st) in &g.attached {
            let Some(p) = pkgs.iter().find(|p| &p.name == name) else { continue };
            let level = self.approval_level(p, Some(st), domain, user);
            if level <= APPROVAL_NONE {
                continue;
            }
            by_level.entry(level).or_default().push(p);
        }
        let mut out = vec![];
        for (level, mut v) in by_level {
            v.sort_by(|a, b| a.first_install_ms.cmp(&b.first_install_ms).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            for p in v {
                out.push((p.name.clone(), level <= APPROVAL_SELECTION));
            }
        }
        Ok(out)
    }

    /// `getAndValidateAttachedLocked`: the package of `id`, or the error code. `Err` is an exception.
    fn find_attached(&self, g: &Inner, pkgs: &[PkgInfo], id: &str, domains: &BTreeSet<String>, for_auto_verify: bool, calling_uid: i32, user_filter: Option<i32>) -> Res<Result<String, i32>> {
        let Some((name, _)) = g.attached.iter().find(|(_, s)| s.id == id) else { return Ok(Err(ERROR_DOMAIN_SET_ID_INVALID)) };
        if let Some(u) = user_filter {
            if self.env.filter_app_access(name, calling_uid, u) {
                return Ok(Err(ERROR_DOMAIN_SET_ID_INVALID));
            }
        }
        let Some(p) = pkgs.iter().find(|p| &p.name == name) else { return Err(unavailable(name)) };
        if domains.is_empty() {
            return Err(DvError::IllegalArgument("Provided domain set cannot be empty".into()));
        }
        let declared: BTreeSet<String> = collect_domains(p, for_auto_verify, true).into_iter().collect();
        // `domains.retainAll(declared)` is true when something was removed
        if !domains.iter().all(|d| declared.contains(d)) {
            return Ok(Err(ERROR_UNKNOWN_DOMAIN));
        }
        Ok(Ok(name.clone()))
    }

    /// `setDomainVerificationStatus` (the verification agent).
    pub fn set_domain_verification_status(&self, c: Caller, id: &str, domains: &BTreeSet<String>, st: i32) -> Res<i32> {
        if st < state::FIRST_VERIFIER_DEFINED && st != state::SUCCESS {
            return Err(DvError::IllegalArgument(format!("Caller is not allowed to set state code {st}")));
        }
        self.assert_approved_verifier(c)?;
        let id = parse_uuid(id)?;
        let pkgs = self.snapshot(0);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        let name = match self.find_attached(&g, &pkgs, &id, domains, true, c.uid, None)? {
            Ok(n) => n,
            Err(code) => return Ok(code),
        };
        let mut newly_verified = vec![];
        {
            let ps = g.attached.get_mut(&name).unwrap();
            for d in domains {
                let prev = ps.states.get(d).copied();
                if let Some(pv) = prev {
                    if pv == st || !state::is_modifiable(pv) {
                        continue;
                    }
                }
                if state::is_verified(st) && !prev.is_some_and(state::is_verified) {
                    newly_verified.push(d.clone());
                }
                ps.states.insert(d.clone(), st);
            }
        }
        // `removeUserStatesForDomain`: a newly verified domain revokes the user selections other packages hold for it
        for d in &newly_verified {
            for (other, os) in g.attached.iter_mut() {
                if other == &name {
                    continue;
                }
                for u in os.users.values_mut() {
                    u.hosts.remove(d);
                }
            }
        }
        self.save(&g);
        Ok(STATUS_OK)
    }

    /// `setDomainVerificationLinkHandlingAllowed`.
    pub fn set_link_handling_allowed(&self, c: Caller, package: &str, allowed: bool, user: i32) -> Res<()> {
        if !self.assert_user_selector(c, Some(package), user)? {
            return Err(unavailable(package));
        }
        let pkgs = self.snapshot(user);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        let Some(ps) = g.attached.get_mut(package) else { return Err(unavailable(package)) };
        ps.users.entry(user).or_insert_with(UserState::new).link_handling_allowed = allowed;
        self.save(&g);
        Ok(())
    }

    /// `setDomainVerificationUserSelection`.
    pub fn set_user_selection(&self, c: Caller, id: &str, domains: &BTreeSet<String>, enabled: bool, user: i32) -> Res<i32> {
        if !self.assert_user_selector(c, None, user)? {
            return Ok(ERROR_DOMAIN_SET_ID_INVALID);
        }
        let id = parse_uuid(id)?;
        let pkgs = self.snapshot(user);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        let name = match self.find_attached(&g, &pkgs, &id, domains, false, c.uid, Some(user))? {
            Ok(n) => n,
            Err(code) => return Ok(code),
        };
        if enabled {
            // `revokeOtherUserSelectionsLocked`: a domain that something stronger than a selection owns cannot be taken
            let own_hosts: BTreeSet<String> = g.attached[&name].users.get(&user).map(|u| u.hosts.clone()).unwrap_or_default();
            let mut to_revoke: Vec<(String, Vec<String>)> = vec![];
            for d in domains {
                if own_hosts.contains(d) {
                    continue;
                }
                let (approved, highest) = self.approved_packages(&g, &pkgs, d, user, APPROVAL_NONE + 1);
                if highest > APPROVAL_SELECTION {
                    return Ok(ERROR_UNABLE_TO_APPROVE);
                }
                to_revoke.push((d.clone(), approved));
            }
            for (d, approved) in to_revoke {
                for pkg in approved {
                    if let Some(u) = g.attached.get_mut(&pkg).and_then(|s| s.users.get_mut(&user)) {
                        u.hosts.remove(&d);
                    }
                }
            }
        }
        let us = g.attached.get_mut(&name).unwrap().users.entry(user).or_insert_with(UserState::new);
        for d in domains {
            if enabled {
                us.hosts.insert(d.clone());
            } else {
                us.hosts.remove(d);
            }
        }
        self.save(&g);
        Ok(STATUS_OK)
    }

    /// `setUriRelativeFilterGroups`: `DOMAIN_VERIFICATION_AGENT`, then the package must be attached (see the module comment).
    pub fn set_uri_relative_filter_groups(&self, c: Caller, package: &str, bundle_is_empty: bool) -> Res<()> {
        self.enforce_calling_or_self(c, PERM_DOMAIN_AGENT, &format!("Caller {} does not hold {PERM_DOMAIN_AGENT}", c.uid))?;
        if bundle_is_empty {
            return Ok(());
        }
        let pkgs = self.snapshot(0);
        let mut g = self.inner.lock().unwrap();
        self.sync(&mut g, &pkgs);
        if !g.attached.contains_key(package) {
            return Err(unavailable(package));
        }
        Ok(())
    }

    /// `enforceCallingOrSelfPermission`: the message is the caller's, without the "Neither user" tail on the first line
    /// (`Context.enforceCallingOrSelfPermission` uses the same wording as `enforcePermission`).
    fn enforce_calling_or_self(&self, c: Caller, perm: &str, msg: &str) -> Res<()> {
        self.enforce(c, perm, msg)
    }
}

fn parse_uuid(s: &str) -> Res<String> {
    // `UUID.fromString`: five dash separated hex groups
    let ok = s.len() == 36 && s.split('-').map(|p| p.len()).eq([8, 4, 4, 4, 12]) && s.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit());
    if ok {
        Ok(s.to_ascii_lowercase())
    } else {
        Err(DvError::IllegalArgument(format!("Invalid UUID string: {s}")))
    }
}

/// A random (version 4) UUID string from the kernel's entropy pool.
pub fn random_uuid() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok();
    if !ok {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        b[..8].copy_from_slice(&t.to_le_bytes());
        b[8..].copy_from_slice(&(n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ std::process::id() as u64).to_le_bytes());
    }
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

// ---- persistence ------------------------------------------------------------------------------------------

fn serialize_store(m: &BTreeMap<String, PkgState>) -> String {
    let mut s = String::from("# rbdomain v1\n");
    for (name, p) in m {
        s.push_str(&format!("pkg {name} {}\n", p.id));
        for (h, st) in &p.states {
            s.push_str(&format!("state {name} {h} {st}\n"));
        }
        for (u, us) in &p.users {
            s.push_str(&format!("user {name} {u} {}\n", us.link_handling_allowed as i32));
            for h in &us.hosts {
                s.push_str(&format!("host {name} {u} {h}\n"));
            }
        }
    }
    s
}

fn parse_store(text: &str) -> BTreeMap<String, PkgState> {
    let mut m: BTreeMap<String, PkgState> = BTreeMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        match f.as_slice() {
            ["pkg", name, id] => {
                m.insert(name.to_string(), PkgState { id: id.to_string(), has_auto_verify_domains: false, states: BTreeMap::new(), users: BTreeMap::new() });
            }
            ["state", name, host, st] => {
                if let (Some(p), Ok(st)) = (m.get_mut(*name), st.parse()) {
                    p.states.insert(host.to_string(), st);
                }
            }
            ["user", name, user, allowed] => {
                if let (Some(p), Ok(u)) = (m.get_mut(*name), user.parse::<i32>()) {
                    p.users.entry(u).or_insert_with(UserState::new).link_handling_allowed = *allowed != "0";
                }
            }
            ["host", name, user, host] => {
                if let (Some(p), Ok(u)) = (m.get_mut(*name), user.parse::<i32>()) {
                    p.users.entry(u).or_insert_with(UserState::new).hosts.insert(host.to_string());
                }
            }
            _ => {}
        }
    }
    m
}

// ================================================================================================================
// the binder face
// ================================================================================================================

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

fn caller() -> Caller {
    Caller { uid: rbbinder::calling_uid() as i32, pid: rbbinder::calling_pid() }
}

/// `writeString` of a `UUID` (`Parcelling.BuiltIn.ForUUID`).
fn write_host_map(r: &mut Parcel, m: &BTreeMap<String, i32>) {
    // `DomainVerificationUtils.writeHostMap`: `targetSizeExceeded` (the map is small here: never), then `writeMap`
    r.write_bool(false);
    r.write_i32(m.len() as i32);
    for (k, v) in m {
        r.write_i32(0); // VAL_STRING
        r.write_string16(Some(k));
        r.write_i32(1); // VAL_INTEGER
        r.write_i32(*v);
    }
}

pub fn write_info(r: &mut Parcel, i: &InfoOut) {
    r.write_i32(1); // writeTypedObject
    r.write_string16(Some(&i.id));
    r.write_string16(Some(&i.package));
    write_host_map(r, &i.host_to_state);
}

pub fn write_user_state(r: &mut Parcel, s: &UserStateOut) {
    r.write_i32(1);
    r.write_i8(if s.link_handling_allowed { 0x8 } else { 0 });
    r.write_string16(Some(&s.id));
    r.write_string16(Some(&s.package));
    r.write_i32(1); // writeTypedObject(UserHandle)
    r.write_i32(s.user);
    write_host_map(r, &s.host_to_state);
}

/// Reads a `DomainSet` parameter (`in DomainSet`): the typed-object marker, then `writeHostSet`.
fn read_domain_set(d: &mut Parcel) -> Result<BTreeSet<String>, Status> {
    if d.read_i32().map_err(pe)? == 0 {
        return Err(Status::null_pointer("Attempt to invoke virtual method 'java.util.Set android.content.pm.verify.domain.DomainSet.getDomains()' on a null object reference"));
    }
    if d.read_bool().map_err(pe)? {
        return Err(Status::illegal_argument("domain set too large"));
    }
    let n = d.read_i32().map_err(pe)?;
    let mut out = BTreeSet::new();
    for _ in 0..n.max(0) {
        if let Some(s) = d.read_string16().map_err(pe)? {
            out.insert(s);
        }
    }
    Ok(out)
}

fn handler(f: impl Fn(&mut Parcel, &mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    Box::new(f)
}

/// The `domain_verification` service over `svc`.
pub fn build_with(log: &Arc<TraceLog>, svc: Arc<DomainVerification>) -> TableFace {
    let mut f = TableFace::new(SERVICE, DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in DOMAIN.iter().enumerate() {
        f = f.method(i as u32 + 1, name, ret, *oneway, None);
    }
    let s = svc.clone();
    f = f.handle("queryValidVerificationPackageNames", handler(move |_d, r| {
        let names = s.query_valid_verification_package_names(caller())?;
        r.write_no_exception();
        r.write_i32(names.len() as i32);
        for n in &names {
            r.write_string16(Some(n));
        }
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getDomainVerificationInfo", handler(move |d, r| {
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        let info = s.get_domain_verification_info(caller(), &package)?;
        r.write_no_exception();
        match info {
            Some(i) => write_info(r, &i),
            None => r.write_i32(0),
        }
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getDomainVerificationUserState", handler(move |d, r| {
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        let user = d.read_i32().map_err(pe)?;
        let st = s.get_domain_verification_user_state(caller(), &package, user)?;
        r.write_no_exception();
        match st {
            Some(st) => write_user_state(r, &st),
            None => r.write_i32(0),
        }
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getOwnersForDomain", handler(move |d, r| {
        let domain = d.read_string16().map_err(pe)?;
        let user = d.read_i32().map_err(pe)?;
        // the stub: `Objects.requireNonNull(domain)`
        let Some(domain) = domain else { return Err(Status::null_pointer("domain")) };
        let owners = s.get_owners_for_domain(caller(), &domain, user)?;
        r.write_no_exception();
        r.write_i32(owners.len() as i32);
        for (pkg, overrideable) in owners {
            r.write_i32(1); // typed list element
            r.write_i8(if overrideable { 0x2 } else { 0 });
            r.write_string16(Some(&pkg));
        }
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setDomainVerificationStatus", handler(move |d, r| {
        let id = d.read_string16().map_err(pe)?.unwrap_or_default();
        let domains = read_domain_set(d)?;
        let st = d.read_i32().map_err(pe)?;
        let code = s.set_domain_verification_status(caller(), &id, &domains, st)?;
        r.write_no_exception();
        r.write_i32(code);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setDomainVerificationLinkHandlingAllowed", handler(move |d, r| {
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        let allowed = d.read_bool().map_err(pe)?;
        let user = d.read_i32().map_err(pe)?;
        s.set_link_handling_allowed(caller(), &package, allowed, user)?;
        r.write_no_exception();
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setDomainVerificationUserSelection", handler(move |d, r| {
        let id = d.read_string16().map_err(pe)?.unwrap_or_default();
        let domains = read_domain_set(d)?;
        let enabled = d.read_bool().map_err(pe)?;
        let user = d.read_i32().map_err(pe)?;
        let code = s.set_user_selection(caller(), &id, &domains, enabled, user)?;
        r.write_no_exception();
        r.write_i32(code);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setUriRelativeFilterGroups", handler(move |d, r| {
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        // the Bundle: typed-object marker, byte length (0 = empty), then the lazily parcelled map
        let marker = d.read_i32().map_err(pe)?;
        let len = if marker != 0 { d.read_i32().map_err(pe)? } else { 0 };
        let pos = d.data_position();
        let _ = d.set_data_position(d.data_size().max(pos));
        s.set_uri_relative_filter_groups(caller(), &package, marker == 0 || len <= 0)?;
        r.write_no_exception();
        Ok(())
    }));
    f = f.handle("getUriRelativeFilterGroups", handler(move |d, r| {
        // no verification agent ever stored a group: the Bundle is empty (`new Bundle()` for any package)
        let _package = d.read_string16().map_err(pe)?;
        let n = d.read_i32().map_err(pe)?;
        for _ in 0..n.max(0) {
            d.read_string16().map_err(pe)?;
        }
        r.write_no_exception();
        r.write_i32(1);
        r.write_i32(0);
        Ok(())
    }));
    f
}

// ================================================================================================================
// the package manager as the environment
// ================================================================================================================

/// `DomainEnv` over `rbpm` (through `Pkgs`) and the permission service.
pub struct PmDomainEnv {
    pub pkgs: Arc<crate::pmglue::Pkgs>,
    pub perms: Arc<dyn rbsvc_am::PermissionQuery>,
}

fn filter_of(f: &rbpm::intent::IntentFilter) -> Filter {
    Filter {
        actions: f.actions.clone(),
        categories: f.categories.clone(),
        schemes: f.schemes.clone(),
        // `AuthorityEntry.getHost()` is the host as written in the manifest, `*` included (rbpm keeps the wildcard apart)
        hosts: f.authorities.iter().map(|a| if a.wild { format!("*{}", a.host) } else { a.host.clone() }).collect(),
        auto_verify: f.auto_verify,
    }
}

impl DomainEnv for PmDomainEnv {
    fn packages(&self, user: i32) -> Vec<PkgInfo> {
        use rbpm::consts::*;
        self.pkgs.pm.with_pm(|pm| {
            pm.package_settings()
                .filter_map(|ps| {
                    let pkg = ps.pkg.as_ref()?;
                    let st = ps.user_state(user);
                    let enabled = match st.enabled_state {
                        COMPONENT_ENABLED_STATE_DEFAULT => pkg.application.enabled,
                        COMPONENT_ENABLED_STATE_ENABLED => true,
                        _ => false,
                    };
                    Some(PkgInfo {
                        name: ps.name.clone(),
                        uid: make_uid(user, ps.app_id),
                        installed: st.installed,
                        enabled,
                        suspended: st.is_suspended(),
                        first_install_ms: st.first_install_time,
                        target_sdk: pkg.target_sdk,
                        filters: pkg.activities.iter().flat_map(|a| a.c.intent_filters.iter().map(filter_of)).collect(),
                    })
                })
                .collect()
        })
    }

    fn user_exists(&self, user: i32) -> bool {
        // `check_user` of the query API: the "android" package is visible in every user that exists
        self.pkgs.pm.with_pm(|pm| pm.is_package_available(rbpm::pm::Caller::system(), "android", user))
    }

    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool {
        matches!(uid, 0 | 1000) || self.perms.check_permission(permission, pid, uid)
    }

    fn is_verifier(&self, uid: i32) -> bool {
        // the verification agent is the privileged app that holds DOMAIN_VERIFICATION_AGENT (a signature|privileged permission)
        self.perms.check_permission(PERM_DOMAIN_AGENT, 0, uid)
    }

    fn filter_app_access(&self, package: &str, calling_uid: i32, user: i32) -> bool {
        use rbpm::consts::MATCH_UNINSTALLED_PACKAGES;
        let caller = rbpm::pm::Caller::new(calling_uid);
        // a package the caller may not see (or that does not exist) is "filtered": it shows as not found
        self.pkgs.pm.with_pm(|pm| pm.get_application_info(caller, package, MATCH_UNINSTALLED_PACKAGES, user)).is_none()
    }
}

static ENV: OnceLock<Arc<dyn DomainEnv>> = OnceLock::new();

/// Plugs the package / permission view in (`system.rs`).
pub fn set_env(e: Arc<dyn DomainEnv>) {
    let _ = ENV.set(e);
}

/// The service for `<data>/system/rbdomain.txt` over the environment plugged in with [`set_env`] (no packages before that).
pub fn build(log: &Arc<TraceLog>, data_dir: &std::path::Path) -> TableFace {
    let env: Arc<dyn DomainEnv> = ENV.get().cloned().unwrap_or_else(|| Arc::new(NoPackages));
    build_with(log, Arc::new(DomainVerification::new(env, Some(data_dir.join("system/rbdomain.txt")))))
}

struct NoPackages;

impl DomainEnv for NoPackages {
    fn packages(&self, _user: i32) -> Vec<PkgInfo> {
        vec![]
    }
    fn user_exists(&self, user: i32) -> bool {
        user == 0
    }
    fn has_permission(&self, uid: i32, _pid: i32, _permission: &str) -> bool {
        matches!(uid, 0 | 1000)
    }
    fn is_verifier(&self, _uid: i32) -> bool {
        false
    }
    fn filter_app_access(&self, _package: &str, _calling_uid: i32, _user: i32) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Remotable;
    use std::sync::atomic::{AtomicU32, Ordering};

    const APP: Caller = Caller { uid: 10102, pid: 100 };
    const SYS: Caller = Caller { uid: 1000, pid: 1 };

    fn filter(hosts: &[&str], auto_verify: bool) -> Filter {
        Filter {
            actions: vec![ACTION_VIEW.into()],
            categories: vec![CATEGORY_DEFAULT.into(), CATEGORY_BROWSABLE.into()],
            schemes: vec!["https".into()],
            hosts: hosts.iter().map(|s| s.to_string()).collect(),
            auto_verify,
        }
    }

    fn pkg(name: &str, uid: i32, install: i64, filters: Vec<Filter>) -> PkgInfo {
        PkgInfo { name: name.into(), uid, installed: true, enabled: true, suspended: false, first_install_ms: install, target_sdk: 36, filters }
    }

    struct FakeEnv {
        pkgs: Mutex<Vec<PkgInfo>>,
        granted: Mutex<Vec<(i32, String)>>,
        verifier: i32,
    }

    impl FakeEnv {
        fn new(pkgs: Vec<PkgInfo>) -> Arc<FakeEnv> {
            Arc::new(FakeEnv { pkgs: Mutex::new(pkgs), granted: Mutex::new(vec![]), verifier: 10200 })
        }
        fn grant(&self, uid: i32, perm: &str) {
            self.granted.lock().unwrap().push((uid, perm.to_string()));
        }
    }

    impl DomainEnv for FakeEnv {
        fn packages(&self, _user: i32) -> Vec<PkgInfo> {
            self.pkgs.lock().unwrap().clone()
        }
        fn user_exists(&self, user: i32) -> bool {
            user == 0
        }
        fn has_permission(&self, uid: i32, _pid: i32, perm: &str) -> bool {
            self.granted.lock().unwrap().iter().any(|(u, p)| *u == uid && p == perm)
        }
        fn is_verifier(&self, uid: i32) -> bool {
            uid == self.verifier
        }
        fn filter_app_access(&self, package: &str, calling_uid: i32, _user: i32) -> bool {
            // an app sees itself and the packages it was given (every package here except "hidden")
            package == "hidden" && calling_uid != 1000
        }
    }

    fn service(env: &Arc<FakeEnv>) -> DomainVerification {
        let n = AtomicU32::new(0);
        DomainVerification::new(env.clone(), None).with_id_generator(move || format!("00000000-0000-4000-8000-{:012x}", n.fetch_add(1, Ordering::Relaxed) + 1))
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn two_apps() -> Arc<FakeEnv> {
        FakeEnv::new(vec![
            pkg("com.a", 10101, 100, vec![filter(&["example.com", "*.example.com", "bad_host"], true), filter(&["plain.org"], false)]),
            pkg("com.b", 10102, 200, vec![filter(&["example.com"], true)]),
            pkg("com.c", 10103, 300, vec![]),
        ])
    }

    #[test]
    fn host_validity_follows_patterns_domain_name() {
        for ok in ["example.com", "*.example.com", "a-b.example.co.uk", "10.0.0.1", "xn--80ak6aa92e.com", "bücher.de", "a.b.cc"] {
            assert!(is_valid_host(ok), "{ok}");
        }
        for bad in ["", "localhost", "*", "*.", "bad_host", "a..b.com", "-a.com", "a-.com", "example.c", "*.*.com", "256.1.1.1", "exa mple.com", "a.b.c1"] {
            assert!(!is_valid_host(bad), "{bad}");
        }
    }

    #[test]
    fn collection_needs_default_category_browsable_view_and_web_schemes() {
        let p = pkg("x", 10001, 0, vec![
            filter(&["a.com"], true),
            Filter { categories: vec![CATEGORY_BROWSABLE.into()], ..filter(&["nodefault.com"], true) },
            Filter { schemes: vec!["https".into(), "custom".into()], ..filter(&["mixed.com"], true) },
            Filter { schemes: vec!["custom".into()], ..filter(&["custom.com"], true) },
            filter(&["notverified.com"], false),
        ]);
        // autoVerify: only the autoVerify filters, and `handlesWebUris(true)` rejects the filter that also has a non-web scheme
        assert_eq!(collect_domains(&p, true, true), vec!["a.com"]);
        // every web domain: `handlesWebUris(false)` accepts any filter with at least one web scheme
        assert_eq!(collect_domains(&p, false, true), vec!["a.com", "mixed.com", "notverified.com"]);
    }

    #[test]
    fn below_sdk_31_every_host_of_a_verifying_app_counts() {
        let mut p = pkg("old", 10001, 0, vec![Filter { categories: vec![CATEGORY_BROWSABLE.into()], ..filter(&["old.com"], true) }]);
        p.target_sdk = 30;
        assert_eq!(collect_domains(&p, true, true), vec!["old.com"]); // no DEFAULT category needed
        p.filters[0].auto_verify = false;
        assert!(collect_domains(&p, true, true).is_empty());
    }

    #[test]
    fn user_state_of_an_app_lists_its_web_domains_none_verified_and_link_handling_allowed() {
        let env = two_apps();
        let s = service(&env);
        let st = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert_eq!(st.package, "com.a");
        assert!(st.link_handling_allowed);
        assert_eq!(st.host_to_state, BTreeMap::from([("*.example.com".to_string(), 0), ("example.com".to_string(), 0), ("plain.org".to_string(), 0)]));
        // a package without web filters has an empty (not null) state
        let c = s.get_domain_verification_user_state(APP, "com.c", 0).unwrap().unwrap();
        assert!(c.host_to_state.is_empty());
        // unknown / invisible packages: NameNotFound -> ServiceSpecificException(1)
        assert_eq!(s.get_domain_verification_user_state(APP, "nope", 0).unwrap_err(), DvError::NameNotFound("Package nope unavailable".into()));
        let mut hidden = vec![pkg("hidden", 10300, 0, vec![])];
        env.pkgs.lock().unwrap().append(&mut hidden);
        assert!(matches!(s.get_domain_verification_user_state(APP, "hidden", 0), Err(DvError::NameNotFound(_))));
        // another user needs INTERACT_ACROSS_USERS; a user that does not exist is a SecurityException
        assert!(matches!(s.get_domain_verification_user_state(APP, "com.a", 10), Err(DvError::Security(m)) if m.contains("INTERACT_ACROSS_USERS")));
        env.grant(APP.uid, PERM_ACROSS_USERS);
        assert_eq!(s.get_domain_verification_user_state(APP, "com.a", 10).unwrap_err(), DvError::Security("User 10 does not exist".into()));
    }

    #[test]
    fn the_domain_set_id_is_stable_and_shared_by_info_and_user_state() {
        let env = two_apps();
        let s = service(&env);
        let a = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().id;
        assert_eq!(s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().id, a);
        let info = s.get_domain_verification_info(SYS, "com.a").unwrap().unwrap();
        assert_eq!(info.id, a);
        // `getDomainVerificationInfo` lists the autoVerify domains only (valid ones), all NO_RESPONSE
        assert_eq!(info.host_to_state, BTreeMap::from([("*.example.com".to_string(), 0), ("example.com".to_string(), 0)]));
        // no autoVerify domain: null
        assert_eq!(s.get_domain_verification_info(SYS, "com.c").unwrap(), None);
        assert!(matches!(s.get_domain_verification_info(SYS, "nope"), Err(DvError::NameNotFound(_))));
    }

    #[test]
    fn who_may_ask_for_the_verification_state() {
        let env = two_apps();
        let s = service(&env);
        // an ordinary app: neither the verifier nor DUMP
        let e = s.get_domain_verification_info(APP, "com.a").unwrap_err();
        assert_eq!(e, DvError::Security("Caller 10102 is not allowed to query domain verification state: Neither user 10102 nor current process has android.permission.DUMP.".into()));
        assert_eq!(s.query_valid_verification_package_names(APP).unwrap_err(), DvError::Security("Caller 10102 does not hold android.permission.DOMAIN_VERIFICATION_AGENT".into()));
        env.grant(APP.uid, PERM_DUMP);
        assert!(s.get_domain_verification_info(APP, "com.a").unwrap().is_some());
        // the verifier needs QUERY_ALL_PACKAGES too
        let agent = Caller { uid: 10200, pid: 5 };
        env.grant(agent.uid, PERM_DOMAIN_AGENT);
        assert!(matches!(s.query_valid_verification_package_names(agent), Err(DvError::Security(m)) if m.contains("QUERY_ALL_PACKAGES")));
        env.grant(agent.uid, PERM_QUERY_ALL);
        assert_eq!(s.query_valid_verification_package_names(agent).unwrap(), vec!["com.a", "com.b"]);
        // a holder of the permission that is not the approved agent
        let other = Caller { uid: 10201, pid: 6 };
        env.grant(other.uid, PERM_DOMAIN_AGENT);
        env.grant(other.uid, PERM_QUERY_ALL);
        assert_eq!(s.query_valid_verification_package_names(other).unwrap_err(), DvError::Security("Caller 10201 is not the approved domain verification agent".into()));
    }

    #[test]
    fn user_selection_is_stored_and_shows_as_selected() {
        let env = two_apps();
        let s = service(&env);
        let id = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().id;
        // the Settings app (UPDATE_DOMAIN_VERIFICATION_USER_SELECTION)
        assert!(matches!(s.set_user_selection(APP, &id, &set(&["example.com"]), true, 0), Err(DvError::Security(m)) if m.contains("edit user selections")));
        env.grant(APP.uid, PERM_USER_SELECTION);
        assert_eq!(s.set_user_selection(APP, &id, &set(&["example.com"]), true, 0).unwrap(), STATUS_OK);
        let st = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert_eq!(st.host_to_state["example.com"], DOMAIN_STATE_SELECTED);
        assert_eq!(st.host_to_state["*.example.com"], DOMAIN_STATE_NONE);
        // unknown domain, empty set, bad id
        assert_eq!(s.set_user_selection(APP, &id, &set(&["other.com"]), true, 0).unwrap(), ERROR_UNKNOWN_DOMAIN);
        assert!(matches!(s.set_user_selection(APP, &id, &set(&[]), true, 0), Err(DvError::IllegalArgument(_))));
        assert_eq!(s.set_user_selection(APP, "00000000-0000-4000-8000-0000000000ff", &set(&["example.com"]), true, 0).unwrap(), ERROR_DOMAIN_SET_ID_INVALID);
        assert_eq!(s.set_user_selection(APP, "not-a-uuid", &set(&["example.com"]), true, 0).unwrap_err(), DvError::IllegalArgument("Invalid UUID string: not-a-uuid".into()));
        // the owner of the domain is the selecting package, and it can be overridden
        env.grant(APP.uid, PERM_QUERY_ALL);
        assert_eq!(s.get_owners_for_domain(APP, "example.com", 0).unwrap(), vec![("com.a".to_string(), true)]);
        // selecting the same host for com.b takes it from com.a (one selection per domain)
        let idb = s.get_domain_verification_user_state(APP, "com.b", 0).unwrap().unwrap().id;
        assert_eq!(s.set_user_selection(APP, &idb, &set(&["example.com"]), true, 0).unwrap(), STATUS_OK);
        assert_eq!(s.get_owners_for_domain(APP, "example.com", 0).unwrap(), vec![("com.b".to_string(), true)]);
        assert_eq!(s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().host_to_state["example.com"], DOMAIN_STATE_NONE);
        // disabling removes it
        assert_eq!(s.set_user_selection(APP, &idb, &set(&["example.com"]), false, 0).unwrap(), STATUS_OK);
        assert!(s.get_owners_for_domain(APP, "example.com", 0).unwrap().is_empty());
    }

    #[test]
    fn link_handling_toggle_turns_a_selection_off_without_forgetting_it() {
        let env = two_apps();
        let s = service(&env);
        env.grant(APP.uid, PERM_USER_SELECTION);
        env.grant(APP.uid, PERM_QUERY_ALL);
        let id = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().id;
        s.set_user_selection(APP, &id, &set(&["plain.org"]), true, 0).unwrap();
        assert_eq!(s.get_owners_for_domain(APP, "plain.org", 0).unwrap().len(), 1);
        s.set_link_handling_allowed(APP, "com.a", false, 0).unwrap();
        let st = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert!(!st.link_handling_allowed);
        assert_eq!(st.host_to_state["plain.org"], DOMAIN_STATE_SELECTED);
        assert!(s.get_owners_for_domain(APP, "plain.org", 0).unwrap().is_empty());
        s.set_link_handling_allowed(APP, "com.a", true, 0).unwrap();
        assert_eq!(s.get_owners_for_domain(APP, "plain.org", 0).unwrap().len(), 1);
        assert!(matches!(s.set_link_handling_allowed(APP, "nope", true, 0), Err(DvError::NameNotFound(_))));
    }

    #[test]
    fn the_verification_agent_verifies_domains_and_that_beats_a_selection() {
        let env = two_apps();
        let s = service(&env);
        env.grant(APP.uid, PERM_USER_SELECTION);
        env.grant(APP.uid, PERM_QUERY_ALL);
        let ida = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().id;
        let idb = s.get_domain_verification_user_state(APP, "com.b", 0).unwrap().unwrap().id;
        s.set_user_selection(APP, &idb, &set(&["example.com"]), true, 0).unwrap();
        // an app cannot verify; the system may, but only code SUCCESS or the verifier's own codes
        assert!(matches!(s.set_domain_verification_status(APP, &ida, &set(&["example.com"]), 1), Err(DvError::Security(_))));
        assert_eq!(s.set_domain_verification_status(SYS, &ida, &set(&["example.com"]), 2).unwrap_err(), DvError::IllegalArgument("Caller is not allowed to set state code 2".into()));
        // a domain that is not an autoVerify domain of the package
        assert_eq!(s.set_domain_verification_status(SYS, &ida, &set(&["plain.org"]), 1).unwrap(), ERROR_UNKNOWN_DOMAIN);
        assert_eq!(s.set_domain_verification_status(SYS, &ida, &set(&["example.com"]), 1).unwrap(), STATUS_OK);
        let st = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert_eq!(st.host_to_state["example.com"], DOMAIN_STATE_VERIFIED);
        // com.b's selection of the newly verified domain was revoked, and the verified owner is not overrideable
        assert_eq!(s.get_domain_verification_user_state(APP, "com.b", 0).unwrap().unwrap().host_to_state["example.com"], DOMAIN_STATE_NONE);
        assert_eq!(s.get_owners_for_domain(APP, "example.com", 0).unwrap(), vec![("com.a".to_string(), false)]);
        // a selection cannot take a verified domain
        assert_eq!(s.set_user_selection(APP, &idb, &set(&["example.com"]), true, 0).unwrap(), ERROR_UNABLE_TO_APPROVE);
        // `getDomainVerificationInfo` shows SUCCESS for the verified host and NO_RESPONSE for the other
        let info = s.get_domain_verification_info(SYS, "com.a").unwrap().unwrap();
        assert_eq!(info.host_to_state["example.com"], 1);
        assert_eq!(info.host_to_state["*.example.com"], 0);
    }

    #[test]
    fn state_codes_map_to_the_public_info_states() {
        assert_eq!(state::to_info_state(state::NO_RESPONSE), 0);
        assert_eq!(state::to_info_state(state::SUCCESS), 1);
        assert_eq!(state::to_info_state(state::APPROVED), 2);
        assert_eq!(state::to_info_state(state::SYS_CONFIG), 2);
        assert_eq!(state::to_info_state(state::DENIED), 2);
        assert_eq!(state::to_info_state(state::MIGRATED), 4);
        assert_eq!(state::to_info_state(state::LEGACY_FAILURE), 3);
        assert_eq!(state::to_info_state(1024 + 5), 1024 + 5);
    }

    #[test]
    fn state_survives_a_restart_and_forgets_removed_packages_and_domains() {
        let dir = std::path::PathBuf::from(std::env::var("TMPDIR").unwrap_or_else(|_| ".".into())).join(format!("rbdomain-test-{}", std::process::id()));
        let path = dir.join("system/rbdomain.txt");
        let env = two_apps();
        env.grant(APP.uid, PERM_USER_SELECTION);
        let id;
        {
            let s = DomainVerification::new(env.clone(), Some(path.clone()));
            id = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap().id;
            s.set_user_selection(APP, &id, &set(&["example.com", "plain.org"]), true, 0).unwrap();
            s.set_link_handling_allowed(APP, "com.a", false, 0).unwrap();
        }
        // restart: the same id, the selection, the toggle
        let s = DomainVerification::new(env.clone(), Some(path.clone()));
        let st = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert_eq!(st.id, id);
        assert!(!st.link_handling_allowed);
        assert_eq!(st.host_to_state["example.com"], DOMAIN_STATE_SELECTED);
        // the manifest no longer declares plain.org: the selection of it goes away (`retainHosts`)
        env.pkgs.lock().unwrap()[0].filters.pop();
        let st = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert!(!st.host_to_state.contains_key("plain.org"));
        // the package is removed: its state (and id) is forgotten
        env.pkgs.lock().unwrap().remove(0);
        assert!(s.get_domain_verification_user_state(APP, "com.a", 0).is_err());
        env.pkgs.lock().unwrap().insert(0, pkg("com.a", 10101, 100, vec![filter(&["example.com"], true)]));
        let again = s.get_domain_verification_user_state(APP, "com.a", 0).unwrap().unwrap();
        assert_ne!(again.id, id);
        assert_eq!(again.host_to_state["example.com"], DOMAIN_STATE_NONE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn call(f: &TableFace, uid: u32, code: u32, write: impl FnOnce(&mut Parcel)) -> (rbbinder::StatusT, Parcel) {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        let st = rbbinder::with_calling_identity(1234, uid, || f.on_transact(code, &mut d, &mut r, 0));
        r.set_data_position(0).unwrap();
        (st, r)
    }

    fn read_map(r: &mut Parcel) -> BTreeMap<String, i32> {
        assert!(!r.read_bool().unwrap());
        let n = r.read_i32().unwrap();
        let mut m = BTreeMap::new();
        for _ in 0..n {
            assert_eq!(r.read_i32().unwrap(), 0);
            let k = r.read_string16().unwrap().unwrap();
            assert_eq!(r.read_i32().unwrap(), 1);
            m.insert(k, r.read_i32().unwrap());
        }
        m
    }

    #[test]
    fn the_table_matches_the_image_and_the_face_speaks_the_framework_parcel_layouts() {
        assert_eq!(DOMAIN.len(), 9);
        let code = |name: &str| DOMAIN.iter().position(|m| m.0 == name).unwrap() as u32 + 1;
        // the crash that started this: transaction 3 is getDomainVerificationUserState
        assert_eq!(code("getDomainVerificationUserState"), 3);
        let env = two_apps();
        env.grant(APP.uid, PERM_USER_SELECTION);
        let face = build_with(&quiet(), Arc::new(service(&env)));
        assert_eq!(face.service, SERVICE);
        assert_eq!(face.descriptor, DESCRIPTOR);

        // getDomainVerificationUserState("com.a", 0)
        let (st, mut r) = call(&face, 10102, 3, |d| {
            d.write_string16(Some("com.a"));
            d.write_i32(0);
        });
        assert_eq!(st, rbbinder::status::OK);
        assert_eq!(r.read_i32().unwrap(), 0); // no exception
        assert_eq!(r.read_i32().unwrap(), 1); // typed object
        assert_eq!(r.read_i32().unwrap(), 0x8); // flags: link handling allowed
        let id = r.read_string16().unwrap().unwrap();
        assert_eq!(r.read_string16().unwrap().unwrap(), "com.a");
        assert_eq!(r.read_i32().unwrap(), 1); // UserHandle typed object
        assert_eq!(r.read_i32().unwrap(), 0);
        let m = read_map(&mut r);
        assert_eq!(m.len(), 3);
        assert_eq!(r.data_avail(), 0);

        // setDomainVerificationUserSelection(id, DomainSet{example.com}, true, 0)
        let (_, mut r) = call(&face, 10102, 7, |d| {
            d.write_string16(Some(&id));
            d.write_i32(1);
            d.write_bool(false);
            d.write_i32(1);
            d.write_string16(Some("example.com"));
            d.write_bool(true);
            d.write_i32(0);
        });
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_i32().unwrap(), STATUS_OK);
        assert_eq!(r.data_avail(), 0);

        // getOwnersForDomain("example.com", 0) needs QUERY_ALL_PACKAGES: SecurityException (exception code -1)
        let (_, mut r) = call(&face, 10102, 4, |d| {
            d.write_string16(Some("example.com"));
            d.write_i32(0);
        });
        assert_eq!(r.read_i32().unwrap(), -1);
        env.grant(APP.uid, PERM_QUERY_ALL);
        let (_, mut r) = call(&face, 10102, 4, |d| {
            d.write_string16(Some("example.com"));
            d.write_i32(0);
        });
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_i32().unwrap(), 1); // one owner
        assert_eq!(r.read_i32().unwrap(), 1); // typed list element
        assert_eq!(r.read_i32().unwrap(), 0x2); // overrideable
        assert_eq!(r.read_string16().unwrap().unwrap(), "com.a");

        // a missing package: ServiceSpecificException(1)
        let (_, mut r) = call(&face, 10102, 3, |d| {
            d.write_string16(Some("nope"));
            d.write_i32(0);
        });
        assert_eq!(r.read_i32().unwrap(), -8); // EX_SERVICE_SPECIFIC
        let _ = r.read_string16();
        let _ = r.read_i32();
        assert_eq!(r.read_i32().unwrap(), INTERNAL_ERROR_NAME_NOT_FOUND);

        // getUriRelativeFilterGroups: an empty Bundle
        let (_, mut r) = call(&face, 10102, 9, |d| {
            d.write_string16(Some("com.a"));
            d.write_i32(1);
            d.write_string16(Some("example.com"));
        });
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 1, 0));
    }

    #[test]
    fn the_real_env_reads_the_manifest_of_an_installed_apk_shape() {
        // PmDomainEnv's filter conversion: a wildcard authority keeps its `*`
        let mut f = rbpm::intent::IntentFilter::new().action(ACTION_VIEW);
        f.categories = vec![CATEGORY_DEFAULT.into(), CATEGORY_BROWSABLE.into()];
        f.schemes = vec!["https".into()];
        f.authorities = vec![rbpm::intent::AuthorityEntry::new("*.example.com", None), rbpm::intent::AuthorityEntry::new("example.com", None)];
        f.auto_verify = true;
        let w = filter_of(&f);
        assert_eq!(w.hosts, vec!["*.example.com", "example.com"]);
        assert!(w.needs_verification());
    }
}
