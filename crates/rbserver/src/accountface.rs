//! `account` (`android.accounts.IAccountManager`): the account manager, for real (docs/GOOGLE.md section 4).
//!
//! What it is: accounts (name, type, password, user data, auth tokens, visibility) kept in `<data>/system/rubisco/accounts.json`;
//! the authenticator registry built from the package manager (every service with the `android.accounts.AccountAuthenticator` action and
//! its meta-data XML, read from the APK with `rbapk`); and the calls that go through an authenticator (`addAccount`, `getAuthToken`,
//! `updateCredentials`, `confirmCredentials`, `editProperties`, `hasFeatures`, `getAccountsByFeatures`, `finishSession`...): the
//! authenticator's service is bound by the activity manager, the call is made on its `IAccountAuthenticator`, and what it answers
//! through our `IAccountAuthenticatorResponse` is relayed to the client's `IAccountManagerResponse` (an auth token is cached on the
//! way, unless the authenticator declares `customTokens`).
//!
//! The rules of the platform that matter to microG are kept: only the app that owns the authenticator of a type (the uid of the service
//! that declares the type) adds, removes or changes accounts of that type, reads their passwords and user data and gets their tokens
//! without a grant (privileged system apps, `priv-app`, get tokens without a grant too, as in AOSP); an app sees the accounts of a type when it holds `GET_ACCOUNTS`/`READ_CONTACTS` or owns the authenticator, and
//! apps with a visibility set for the account (`setAccountVisibility`). Changes are announced with `LOGIN_ACCOUNTS_CHANGED` and
//! `VISIBLE_ACCOUNTS_CHANGED`. Not done (documented in docs/GOOGLE.md): the "allow this app to use the account" dialog
//! (`GrantCredentialsPermissionActivity`: an app that is not the authenticator and holds no grant is refused), shared / restricted
//! profiles, account copy to another user.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use rbabi_intent::{Bundle, ParcelableValue, Value};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::{Parcel, SpIBinder, Status, FLAG_ONEWAY};
use rbpm::json::Json;

use crate::appface_data::ACCOUNT;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "account";
pub const DESCRIPTOR: &str = "android.accounts.IAccountManager";
const AUTH_DESCRIPTOR: &str = "android.accounts.IAccountAuthenticator";
const AUTH_RESPONSE_DESCRIPTOR: &str = "android.accounts.IAccountAuthenticatorResponse";
const RESPONSE_DESCRIPTOR: &str = "android.accounts.IAccountManagerResponse";
pub const AUTHENTICATOR_ACTION: &str = "android.accounts.AccountAuthenticator";

/// `AccountManager.ERROR_CODE_*`.
pub const ERROR_CODE_REMOTE_EXCEPTION: i32 = 1;
pub const ERROR_CODE_BAD_ARGUMENTS: i32 = 7;
pub const ERROR_CODE_BAD_REQUEST: i32 = 8;
pub const ERROR_CODE_UNSUPPORTED_OPERATION: i32 = 6;
/// `AccountManager.VISIBILITY_*`.
pub const VISIBILITY_UNDEFINED: i32 = 0;
pub const VISIBILITY_VISIBLE: i32 = 1;
pub const VISIBILITY_NOT_VISIBLE: i32 = 3;

/// `IAccountAuthenticator` transaction codes (AIDL order).
mod auth {
    pub const ADD_ACCOUNT: u32 = 1;
    pub const CONFIRM_CREDENTIALS: u32 = 2;
    pub const GET_AUTH_TOKEN: u32 = 3;
    pub const GET_AUTH_TOKEN_LABEL: u32 = 4;
    pub const UPDATE_CREDENTIALS: u32 = 5;
    pub const EDIT_PROPERTIES: u32 = 6;
    pub const HAS_FEATURES: u32 = 7;
    pub const GET_ACCOUNT_REMOVAL_ALLOWED: u32 = 8;
    pub const START_ADD_ACCOUNT_SESSION: u32 = 11;
    pub const START_UPDATE_CREDENTIALS_SESSION: u32 = 12;
    pub const FINISH_SESSION: u32 = 13;
    pub const IS_CREDENTIALS_UPDATE_SUGGESTED: u32 = 14;
}

/// An account authenticator found in a package (`RegisteredServicesCache<AuthenticatorDescription>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthType {
    pub account_type: String,
    pub package: String,
    pub class: String,
    pub uid: i32,
    pub label: i32,
    pub icon: i32,
    pub small_icon: i32,
    pub preferences: i32,
    pub custom_tokens: bool,
}

/// What the account manager needs of the rest of the system.
pub trait AccountEnv: Send + Sync {
    fn authenticators(&self, user: i32) -> Vec<AuthType>;
    fn has_permission(&self, uid: i32, permission: &str) -> bool;
    /// Binds `a`'s service (with `BIND_AUTO_CREATE`) and calls `done` with its binder, or `None` when it cannot be bound.
    fn bind(&self, a: &AuthType, user: i32, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>);
    fn unbind(&self, a: &AuthType, user: i32);
    fn broadcast(&self, action: &str, user: i32);
    /// Does `uid` run a privileged system app (`priv-app`; `PRIVATE_FLAG_PRIVILEGED`)? AOSP hands such callers every account's auth
    /// tokens without a grant (`AccountManagerService.permissionIsGranted`: Play Store, Play services, the setup wizard).
    fn is_privileged(&self, _uid: i32) -> bool {
        false
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Acc {
    pub name: String,
    pub account_type: String,
    pub password: Option<String>,
    pub user_data: BTreeMap<String, String>,
    pub tokens: BTreeMap<String, String>,
    pub previous_name: Option<String>,
    pub visibility: BTreeMap<String, i32>,
}

impl Acc {
    fn to_json(&self) -> Json {
        let map = |m: &BTreeMap<String, String>| Json::Obj(m.iter().map(|(k, v)| (k.clone(), Json::Str(v.clone()))).collect());
        Json::obj()
            .with("name", self.name.as_str())
            .with("type", self.account_type.as_str())
            .with("password", self.password.clone())
            .with("data", map(&self.user_data))
            .with("tokens", map(&self.tokens))
            .with("previous", self.previous_name.clone())
            .with("visibility", Json::Obj(self.visibility.iter().map(|(k, v)| (k.clone(), Json::Int(*v as i64))).collect()))
    }
    fn from_json(j: &Json) -> Acc {
        let map = |k: &str| -> BTreeMap<String, String> {
            match j.get(k) {
                Some(Json::Obj(m)) => m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect(),
                _ => BTreeMap::new(),
            }
        };
        Acc {
            name: j.str_or("name", ""),
            account_type: j.str_or("type", ""),
            password: j.s("password"),
            user_data: map("data"),
            tokens: map("tokens"),
            previous_name: j.s("previous"),
            visibility: match j.get("visibility") {
                Some(Json::Obj(m)) => m.iter().filter_map(|(k, v)| v.as_i64().map(|i| (k.clone(), i as i32))).collect(),
                _ => BTreeMap::new(),
            },
        }
    }
}

pub struct AccountService {
    path: PathBuf,
    accounts: Mutex<Vec<Acc>>,
    env: OnceLock<Arc<dyn AccountEnv>>,
    /// bindings that stay alive while a call is in flight
    inflight: Mutex<Vec<SpIBinder>>,
}

fn user_of(uid: i32) -> i32 {
    uid / 100_000
}

type Reply = std::result::Result<(), Status>;

static GLOBAL: OnceLock<Arc<AccountService>> = OnceLock::new();

/// The one account manager of the server (`init` names its file first; the default is `/data/system/rubisco/accounts.json`).
pub fn global() -> &'static Arc<AccountService> {
    GLOBAL.get_or_init(|| AccountService::new(PathBuf::from("/data/system/rubisco/accounts.json")))
}

/// Sets where the accounts live, before the first [`global`] call (`<data>/system/rubisco/accounts.json`).
pub fn init(data: &str) {
    let _ = GLOBAL.set(AccountService::new(PathBuf::from(data).join("system/rubisco/accounts.json")));
}

impl AccountService {
    pub fn new(path: PathBuf) -> Arc<AccountService> {
        let accounts = std::fs::read_to_string(&path).ok().and_then(|t| Json::parse(&t).ok()).map(|j| j.arr("accounts").iter().map(Acc::from_json).collect()).unwrap_or_default();
        Arc::new(AccountService { path, accounts: Mutex::new(accounts), env: OnceLock::new(), inflight: Mutex::new(vec![]) })
    }

    pub fn set_env(&self, e: Arc<dyn AccountEnv>) {
        let _ = self.env.set(e);
    }

    fn env(&self) -> Option<&Arc<dyn AccountEnv>> {
        self.env.get()
    }

    fn save(&self, accounts: &[Acc]) {
        let j = Json::obj().with("accounts", Json::Arr(accounts.iter().map(|a| a.to_json()).collect()));
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = self.path.with_extension("json.part");
        if std::fs::write(&tmp, j.to_string_pretty()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    fn changed(&self, user: i32) {
        if let Some(e) = self.env() {
            // `AccountManagerService.sendAccountsChangedBroadcast`: the legacy one and the visibility-aware one
            e.broadcast("android.accounts.LOGIN_ACCOUNTS_CHANGED", user);
            e.broadcast("android.accounts.action.VISIBLE_ACCOUNTS_CHANGED", user);
        }
    }

    pub fn authenticators(&self, user: i32) -> Vec<AuthType> {
        self.env().map(|e| e.authenticators(user)).unwrap_or_default()
    }

    fn authenticator_of(&self, account_type: &str, user: i32) -> Option<AuthType> {
        self.authenticators(user).into_iter().find(|a| a.account_type == account_type)
    }

    /// The caller owns the authenticator of `account_type` (or is the system).
    fn owns(&self, uid: i32, account_type: &str) -> bool {
        uid == 1000 || uid == 0 || self.authenticator_of(account_type, user_of(uid)).is_some_and(|a| a.uid == uid)
    }

    /// `AccountManagerService.permissionIsGranted` without explicit grants: the system, the authenticator's own app, or a privileged app.
    fn token_access(&self, uid: i32, account_type: &str) -> bool {
        self.owns(uid, account_type) || self.env().is_some_and(|e| e.is_privileged(uid))
    }

    /// May `uid` / `package` see accounts of `account_type`?
    fn can_see(&self, uid: i32, package: Option<&str>, a: &Acc) -> bool {
        // the shell (adb) sees every account like the system does: it is the debugging identity
        if uid == 2000 {
            return true;
        }
        // asked FOR a hidden app: microG's provider (the owner of the type) calls `getAccountsByTypeForPackage(type, <the app>)` on its behalf,
        // so this comes before the owner's own right to see everything
        if package.is_some_and(crate::google::accounts_hidden_from) {
            return false;
        }
        if self.owns(uid, &a.account_type) {
            return true;
        }
        if let Some(p) = package {
            match a.visibility.get(p) {
                Some(&VISIBILITY_VISIBLE) | Some(2) => return true,
                Some(&VISIBILITY_NOT_VISIBLE) | Some(4) => return false,
                _ => {}
            }
        }
        self.env().is_some_and(|e| e.has_permission(uid, "android.permission.GET_ACCOUNTS") || e.has_permission(uid, "android.permission.READ_CONTACTS") || e.has_permission(uid, "android.permission.GET_ACCOUNTS_PRIVILEGED"))
    }

    pub fn accounts_of(&self, ty: Option<&str>) -> Vec<Acc> {
        self.accounts.lock().unwrap().iter().filter(|a| ty.is_none_or(|t| a.account_type == t)).cloned().collect()
    }

    fn find<'a>(list: &'a mut [Acc], name: &str, ty: &str) -> Option<&'a mut Acc> {
        list.iter_mut().find(|a| a.name == name && a.account_type == ty)
    }

    /// `addAccountExplicitly`: refused for an empty name / type, a duplicate, or a caller that does not own the type's authenticator.
    pub fn add_explicitly(&self, uid: i32, account: &AccountId, password: Option<String>, extras: Option<&Bundle>, visibility: &BTreeMap<String, i32>) -> bool {
        if account.name.is_empty() || account.account_type.is_empty() || !self.owns(uid, &account.account_type) {
            return false;
        }
        let mut list = self.accounts.lock().unwrap();
        if list.iter().any(|a| a.name == account.name && a.account_type == account.account_type) {
            return false;
        }
        let mut acc = Acc { name: account.name.clone(), account_type: account.account_type.clone(), password, visibility: visibility.clone(), ..Default::default() };
        if let Some(b) = extras {
            for k in b.keys() {
                if let Some(Value::String(s)) = b.get(&k) {
                    acc.user_data.insert(k.clone(), s.clone());
                }
            }
        }
        list.push(acc);
        self.save(&list);
        drop(list);
        self.changed(user_of(uid));
        true
    }

    pub fn remove(&self, account: &AccountId) -> bool {
        let mut list = self.accounts.lock().unwrap();
        let before = list.len();
        list.retain(|a| !(a.name == account.name && a.account_type == account.account_type));
        let removed = list.len() != before;
        if removed {
            self.save(&list);
        }
        removed
    }
}

/// `android.accounts.Account` (name, type; `accessId` is not kept).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AccountId {
    pub name: String,
    pub account_type: String,
}

impl AccountId {
    pub fn read(p: &mut Parcel) -> rbbinder::PResult<Option<AccountId>> {
        if p.read_i32()? == 0 {
            return Ok(None);
        }
        let name = p.read_string16()?.unwrap_or_default();
        let account_type = p.read_string16()?.unwrap_or_default();
        let _access_id = p.read_string16()?;
        Ok(Some(AccountId { name, account_type }))
    }
    pub fn write_body(&self, p: &mut Parcel) {
        p.write_string16(Some(&self.name));
        p.write_string16(Some(&self.account_type));
        p.write_string16(None);
    }
    pub fn write_typed(&self, p: &mut Parcel) {
        p.write_i32(1);
        self.write_body(p);
    }
    fn bytes(&self) -> Vec<u8> {
        let mut p = Parcel::new();
        self.write_body(&mut p);
        p.data().to_vec()
    }
}

fn account_arg(p: &mut Parcel) -> std::result::Result<AccountId, Status> {
    AccountId::read(p).map_err(|e| Status::Transport(e))?.ok_or_else(|| Status::illegal_argument("account is null".to_string()))
}

fn bundle_arg(p: &mut Parcel) -> std::result::Result<Option<Bundle>, Status> {
    read_typed_object::<Bundle>(p).map_err(Status::Transport)
}

/// `Parcel.readValue` of a `String` (VAL_STRING = 0) / `Integer` (VAL_INTEGER = 1): the only types `visibility` maps hold.
fn value_string(p: &mut Parcel) -> std::result::Result<String, Status> {
    if t(p.read_i32())? != 0 {
        return Err(Status::illegal_argument("a map key is not a String".to_string()));
    }
    Ok(t(p.read_string16())?.unwrap_or_default())
}

fn value_int(p: &mut Parcel) -> std::result::Result<i32, Status> {
    if t(p.read_i32())? != 1 {
        return Err(Status::illegal_argument("a visibility is not an Integer".to_string()));
    }
    t(p.read_i32())
}

fn strings(p: &mut Parcel) -> std::result::Result<Vec<String>, Status> {
    Ok(p.read_string_array().map_err(Status::Transport)?.unwrap_or_default().into_iter().flatten().collect())
}

fn t<T>(r: rbbinder::PResult<T>) -> std::result::Result<T, Status> {
    r.map_err(Status::Transport)
}

// ---- IAccountManagerResponse (client) ----------------------------------------------------------------------------------

fn respond_result(client: &SpIBinder, b: &Bundle) {
    let mut d = Parcel::new();
    d.write_interface_token(RESPONSE_DESCRIPTOR);
    write_typed_object(&mut d, Some(b));
    let _ = client.transact(1, &d, FLAG_ONEWAY);
}

fn respond_error(client: &SpIBinder, code: i32, message: &str) {
    let mut d = Parcel::new();
    d.write_interface_token(RESPONSE_DESCRIPTOR);
    d.write_i32(code);
    d.write_string16(Some(message));
    let _ = client.transact(2, &d, FLAG_ONEWAY);
}

fn bool_result(v: bool) -> Bundle {
    let mut b = Bundle::new();
    b.put("booleanResult", Value::Boolean(v));
    b
}

fn account_value(a: &AccountId) -> ParcelableValue {
    ParcelableValue::from_bytes("android.accounts.Account", a.bytes()).expect("aligned")
}

// ---- calls through an authenticator --------------------------------------------------------------------------------------

type PostProcess = Box<dyn Fn(&AccountService, &Bundle) + Send + Sync>;

impl AccountService {
    /// Binds the authenticator of `account_type`, makes the call `make(authenticator, our_response)` and relays the answer to `client`.
    fn through_authenticator(self: &Arc<Self>, account_type: &str, user: i32, client: Option<SpIBinder>, post: Option<PostProcess>, make: Box<dyn FnOnce(&SpIBinder, &SpIBinder) -> bool + Send>) {
        let fail = |c: &Option<SpIBinder>, code: i32, m: &str| {
            if let Some(c) = c {
                respond_error(c, code, m);
            }
        };
        let (Some(env), Some(a)) = (self.env().cloned(), self.authenticator_of(account_type, user)) else {
            return fail(&client, ERROR_CODE_BAD_ARGUMENTS, &format!("no authenticator for account type {account_type}"));
        };
        let me = self.clone();
        let done_client = client.clone();
        let a2 = a.clone();
        let env2 = env.clone();
        env.bind(
            &a,
            user,
            Box::new(move |binder| {
                let Some(auth) = binder else { return fail(&done_client, ERROR_CODE_REMOTE_EXCEPTION, "the authenticator service could not be bound") };
                // our IAccountAuthenticatorResponse: forwards to the client, then lets the authenticator go
                let (c2, a3, env3, me2) = (done_client.clone(), a2.clone(), env2.clone(), me.clone());
                let response = SpIBinder::new_local(rbbinder::binder::FnService {
                    descriptor: AUTH_RESPONSE_DESCRIPTOR.into(),
                    f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                        if !d.enforce_interface(AUTH_RESPONSE_DESCRIPTOR) {
                            return 0;
                        }
                        let mut finished = false;
                        match code {
                            1 => {
                                // onResult(Bundle)
                                if let Ok(Some(b)) = read_typed_object::<Bundle>(d) {
                                    if let Some(p) = &post {
                                        p(&me2, &b);
                                    }
                                    if let Some(c) = &c2 {
                                        respond_result(c, &b);
                                    }
                                }
                                finished = true;
                            }
                            2 => {} // onRequestContinued
                            3 => {
                                // onError(int, String)
                                let (e, m) = (d.read_i32().unwrap_or(ERROR_CODE_REMOTE_EXCEPTION), d.read_string16().ok().flatten().unwrap_or_default());
                                if let Some(c) = &c2 {
                                    respond_error(c, e, &m);
                                }
                                finished = true;
                            }
                            _ => {}
                        }
                        if finished {
                            let (env3, a3) = (env3.clone(), a3.clone());
                            std::thread::spawn(move || env3.unbind(&a3, user));
                        }
                        0
                    },
                });
                me.inflight.lock().unwrap().push(response.clone());
                if !make(&auth, &response) {
                    fail(&done_client, ERROR_CODE_REMOTE_EXCEPTION, "the authenticator call failed");
                }
            }),
        );
    }
}

fn auth_call(auth: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> bool {
    let mut d = Parcel::new();
    d.write_interface_token(AUTH_DESCRIPTOR);
    build(&mut d);
    auth.transact(code, &d, FLAG_ONEWAY).is_ok()
}

fn write_string_array(p: &mut Parcel, v: &[String]) {
    p.write_i32(v.len() as i32);
    for s in v {
        p.write_string16(Some(s));
    }
}

fn h(svc: &Arc<AccountService>, f: impl Fn(&Arc<AccountService>, &mut Parcel, &mut Parcel) -> Reply + Send + Sync + 'static) -> Handler {
    let svc = svc.clone();
    Box::new(move |d, r| {
        r.write_no_exception();
        f(&svc, d, r)
    })
}

fn caller() -> (i32, i32) {
    (rbbinder::calling_uid() as i32, rbbinder::calling_pid())
}

fn write_accounts(r: &mut Parcel, list: &[Acc]) {
    r.write_i32(list.len() as i32);
    for a in list {
        AccountId { name: a.name.clone(), account_type: a.account_type.clone() }.write_typed(r);
    }
}

/// The face. `roster` is the same table `appface` used (`ACCOUNT`), so the transaction codes are the AIDL's.
pub fn build(log: &Arc<TraceLog>, svc: &Arc<AccountService>) -> TableFace {
    let mut f = crate::appface::plain(SERVICE, DESCRIPTOR, ACCOUNT, log);
    macro_rules! add {
        ($name:expr, $body:expr) => {
            f = f.handle($name, h(svc, $body));
        };
    }
    add!("getAuthenticatorTypes", |s, d, r| {
        let user = t(d.read_i32())?;
        let v = s.authenticators(user);
        r.write_i32(v.len() as i32);
        for a in v {
            r.write_i32(1);
            r.write_string16(Some(&a.account_type));
            r.write_string16(Some(&a.package));
            r.write_i32(a.label);
            r.write_i32(a.icon);
            r.write_i32(a.small_icon);
            r.write_i32(a.preferences);
            r.write_i32(a.custom_tokens as i32);
        }
        Ok(())
    });
    add!("getAccountsAsUser", |s, d, r| {
        let (ty, _user, pkg) = (t(d.read_string16())?, t(d.read_i32())?, t(d.read_string16())?);
        let (uid, _) = caller();
        let v: Vec<Acc> = s.accounts_of(ty.as_deref()).into_iter().filter(|a| s.can_see(uid, pkg.as_deref(), a)).collect();
        write_accounts(r, &v);
        Ok(())
    });
    add!("getAccountsForPackage", |s, d, r| {
        let (pkg, uid, _op) = (t(d.read_string16())?, t(d.read_i32())?, t(d.read_string16())?);
        let v: Vec<Acc> = s.accounts_of(None).into_iter().filter(|a| s.can_see(uid, pkg.as_deref(), a)).collect();
        write_accounts(r, &v);
        Ok(())
    });
    add!("getAccountsByTypeForPackage", |s, d, r| {
        let (ty, pkg, _op) = (t(d.read_string16())?, t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        let v: Vec<Acc> = s.accounts_of(ty.as_deref()).into_iter().filter(|a| s.can_see(uid, pkg.as_deref(), a)).collect();
        write_accounts(r, &v);
        Ok(())
    });
    add!("addAccountExplicitly", |s, d, r| {
        let (acc, pw, extras, _op) = (account_arg(d)?, t(d.read_string16())?, bundle_arg(d)?, t(d.read_string16())?);
        let (uid, _) = caller();
        // `AccountManagerService.addAccountExplicitly`: a caller that is not the authenticator's own app gets a SecurityException
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} is not the authenticator of {} accounts", acc.account_type)));
        }
        r.write_bool(s.add_explicitly(uid, &acc, pw, extras.as_ref(), &BTreeMap::new()));
        Ok(())
    });
    add!("addAccountExplicitlyWithVisibility", |s, d, r| {
        let (acc, pw, extras) = (account_arg(d)?, t(d.read_string16())?, bundle_arg(d)?);
        // `in Map visibility`: written with `writeMap` (a count and key/value `writeValue`s): only String -> Integer pairs matter
        let n = t(d.read_i32())?;
        let mut vis = BTreeMap::new();
        for _ in 0..n.max(0) {
            let (k, v) = (value_string(d)?, value_int(d)?);
            vis.insert(k, v);
        }
        let _op = t(d.read_string16())?;
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} is not the authenticator of {} accounts", acc.account_type)));
        }
        r.write_bool(s.add_explicitly(uid, &acc, pw, extras.as_ref(), &vis));
        Ok(())
    });
    add!("removeAccountExplicitly", |s, d, r| {
        let acc = account_arg(d)?;
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} is not the authenticator of {} accounts", acc.account_type)));
        }
        let ok = s.remove(&acc);
        if ok {
            s.changed(user_of(uid));
        }
        r.write_bool(ok);
        Ok(())
    });
    add!("removeAccountAsUser", |s, d, _r| {
        let (resp, acc, _expect, user) = (t(d.read_strong_binder())?, account_arg(d)?, t(d.read_bool())?, t(d.read_i32())?);
        let (uid, _) = caller();
        // the authenticator may veto (`getAccountRemovalAllowed`); an authenticator that cannot be reached does not keep the account
        let s2 = s.clone();
        let acc2 = acc.clone();
        let client = resp.clone();
        let post: PostProcess = Box::new(move |me, b| {
            if b.get_bool_or("booleanResult", true) {
                me.remove(&acc2);
                me.changed(user);
            }
        });
        let _ = uid;
        if s2.authenticator_of(&acc.account_type, user).is_some() {
            let a3 = acc.clone();
            s2.through_authenticator(&acc.account_type, user, client, Some(post), Box::new(move |auth, resp| auth_call(auth, auth::GET_ACCOUNT_REMOVAL_ALLOWED, |p| {
                p.write_strong_binder(Some(resp));
                a3.write_typed(p);
            })));
        } else {
            let existed = s2.remove(&acc);
            if existed {
                s2.changed(user);
            }
            if let Some(c) = resp {
                respond_result(&c, &bool_result(existed));
            }
        }
        Ok(())
    });
    add!("getPassword", |s, d, r| {
        let acc = account_arg(d)?;
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} may not read the password of a {} account", acc.account_type)));
        }
        let v = s.accounts.lock().unwrap().iter().find(|a| a.name == acc.name && a.account_type == acc.account_type).and_then(|a| a.password.clone());
        r.write_string16(v.as_deref());
        Ok(())
    });
    add!("getUserData", |s, d, r| {
        let (acc, key) = (account_arg(d)?, t(d.read_string16())?.unwrap_or_default());
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} may not read user data of a {} account", acc.account_type)));
        }
        let v = s.accounts.lock().unwrap().iter().find(|a| a.name == acc.name && a.account_type == acc.account_type).and_then(|a| a.user_data.get(&key).cloned());
        r.write_string16(v.as_deref());
        Ok(())
    });
    add!("setUserData", |s, d, _r| {
        let (acc, key, value) = (account_arg(d)?, t(d.read_string16())?.unwrap_or_default(), t(d.read_string16())?);
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} may not change user data of a {} account", acc.account_type)));
        }
        let mut list = s.accounts.lock().unwrap();
        if let Some(a) = AccountService::find(&mut list, &acc.name, &acc.account_type) {
            match value {
                Some(v) => a.user_data.insert(key, v),
                None => a.user_data.remove(&key),
            };
        }
        s.save(&list);
        Ok(())
    });
    add!("setPassword", |s, d, _r| {
        let (acc, pw) = (account_arg(d)?, t(d.read_string16())?);
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security(format!("uid {uid} may not set the password of a {} account", acc.account_type)));
        }
        let mut list = s.accounts.lock().unwrap();
        if let Some(a) = AccountService::find(&mut list, &acc.name, &acc.account_type) {
            a.password = pw;
            a.tokens.clear();
        }
        s.save(&list);
        Ok(())
    });
    add!("clearPassword", |s, d, _r| {
        let acc = account_arg(d)?;
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security("only the authenticator may clear a password".to_string()));
        }
        let mut list = s.accounts.lock().unwrap();
        if let Some(a) = AccountService::find(&mut list, &acc.name, &acc.account_type) {
            a.password = None;
        }
        s.save(&list);
        Ok(())
    });
    add!("peekAuthToken", |s, d, r| {
        let (acc, ty) = (account_arg(d)?, t(d.read_string16())?.unwrap_or_default());
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security("only the authenticator may peek at its auth tokens".to_string()));
        }
        let v = s.accounts.lock().unwrap().iter().find(|a| a.name == acc.name && a.account_type == acc.account_type).and_then(|a| a.tokens.get(&ty).cloned());
        r.write_string16(v.as_deref());
        Ok(())
    });
    add!("setAuthToken", |s, d, _r| {
        let (acc, ty, tok) = (account_arg(d)?, t(d.read_string16())?.unwrap_or_default(), t(d.read_string16())?);
        let (uid, _) = caller();
        if !s.owns(uid, &acc.account_type) {
            return Err(Status::security("only the authenticator may set its auth tokens".to_string()));
        }
        let mut list = s.accounts.lock().unwrap();
        if let Some(a) = AccountService::find(&mut list, &acc.name, &acc.account_type) {
            match tok {
                Some(v) => a.tokens.insert(ty, v),
                None => a.tokens.remove(&ty),
            };
        }
        s.save(&list);
        Ok(())
    });
    add!("invalidateAuthToken", |s, d, _r| {
        let (ty, tok) = (t(d.read_string16())?.unwrap_or_default(), t(d.read_string16())?.unwrap_or_default());
        let mut list = s.accounts.lock().unwrap();
        for a in list.iter_mut().filter(|a| a.account_type == ty) {
            a.tokens.retain(|_, v| *v != tok);
        }
        s.save(&list);
        Ok(())
    });
    add!("accountAuthenticated", |s, d, r| {
        let acc = account_arg(d)?;
        let (uid, _) = caller();
        r.write_bool(s.owns(uid, &acc.account_type) && s.accounts.lock().unwrap().iter().any(|a| a.name == acc.name && a.account_type == acc.account_type));
        Ok(())
    });
    add!("getPreviousName", |s, d, r| {
        let acc = account_arg(d)?;
        let v = s.accounts.lock().unwrap().iter().find(|a| a.name == acc.name && a.account_type == acc.account_type).and_then(|a| a.previous_name.clone());
        r.write_string16(v.as_deref());
        Ok(())
    });
    add!("renameAccount", |s, d, _r| {
        let (resp, acc, new) = (t(d.read_strong_binder())?, account_arg(d)?, t(d.read_string16())?.unwrap_or_default());
        let (uid, _) = caller();
        let mut list = s.accounts.lock().unwrap();
        let ok = s.owns(uid, &acc.account_type) && !new.is_empty() && !list.iter().any(|a| a.name == new && a.account_type == acc.account_type);
        if ok {
            if let Some(a) = AccountService::find(&mut list, &acc.name, &acc.account_type) {
                a.previous_name = Some(a.name.clone());
                a.name = new.clone();
            }
            s.save(&list);
        }
        drop(list);
        if ok {
            s.changed(user_of(uid));
        }
        if let Some(c) = resp {
            let mut b = Bundle::new();
            b.put("authAccount", Value::String(new));
            b.put("accountType", Value::String(acc.account_type));
            if !ok {
                respond_error(&c, ERROR_CODE_BAD_ARGUMENTS, "rename refused");
            } else {
                respond_result(&c, &b);
            }
        }
        Ok(())
    });
    add!("getAccountVisibility", |s, d, r| {
        let (acc, pkg) = (account_arg(d)?, t(d.read_string16())?.unwrap_or_default());
        let v = s.accounts.lock().unwrap().iter().find(|a| a.name == acc.name && a.account_type == acc.account_type).map(|a| a.visibility.get(&pkg).copied().unwrap_or(VISIBILITY_UNDEFINED)).unwrap_or(VISIBILITY_NOT_VISIBLE);
        r.write_i32(v);
        Ok(())
    });
    add!("setAccountVisibility", |s, d, r| {
        let (acc, pkg, vis) = (account_arg(d)?, t(d.read_string16())?.unwrap_or_default(), t(d.read_i32())?);
        let (uid, _) = caller();
        let mut list = s.accounts.lock().unwrap();
        let ok = s.owns(uid, &acc.account_type);
        if ok {
            if let Some(a) = AccountService::find(&mut list, &acc.name, &acc.account_type) {
                a.visibility.insert(pkg, vis);
            }
            s.save(&list);
        }
        r.write_bool(ok);
        Ok(())
    });
    add!("hasAccountAccess", |s, d, r| {
        let (acc, pkg) = (account_arg(d)?, t(d.read_string16())?);
        let (uid, _) = caller();
        let a = s.accounts_of(Some(&acc.account_type)).into_iter().find(|a| a.name == acc.name);
        r.write_bool(a.is_some_and(|a| s.can_see(uid, pkg.as_deref(), &a)));
        Ok(())
    });
    // `registerAccountListener`: clients also listen for the broadcast; nothing to remember
    add!("registerAccountListener", |_s, d, _r| {
        let _ = (t(d.read_string_array())?, t(d.read_string16())?);
        Ok(())
    });
    add!("unregisterAccountListener", |_s, d, _r| {
        let _ = (t(d.read_string_array())?, t(d.read_string16())?);
        Ok(())
    });
    add!("onAccountAccessed", |_s, d, _r| {
        let _ = t(d.read_string16())?;
        Ok(())
    });
    add!("someUserHasAccount", |s, d, r| {
        let acc = account_arg(d)?;
        r.write_bool(s.accounts.lock().unwrap().iter().any(|a| a.name == acc.name && a.account_type == acc.account_type));
        Ok(())
    });

    // ---- calls through an authenticator ----------------------------------------------------------------------------------
    // addAccount(response, accountType, authTokenType, requiredFeatures, expectActivityLaunch, options)
    for (name, code, as_user) in [("addAccount", auth::ADD_ACCOUNT, false), ("addAccountAsUser", auth::ADD_ACCOUNT, true), ("startAddAccountSession", auth::START_ADD_ACCOUNT_SESSION, false)] {
        add!(name, move |s, d, _r| {
            let (resp, ty, tok, feats, _expect, opts) = (t(d.read_strong_binder())?, t(d.read_string16())?.unwrap_or_default(), t(d.read_string16())?, strings(d)?, t(d.read_bool())?, bundle_arg(d)?);
            let user = if as_user { t(d.read_i32())? } else { user_of(caller().0) };
            let ty2 = ty.clone();
            s.through_authenticator(&ty, user, resp, None, Box::new(move |auth, resp| auth_call(auth, code, |p| {
                p.write_strong_binder(Some(resp));
                p.write_string16(Some(&ty2));
                p.write_string16(tok.as_deref());
                write_string_array(p, &feats);
                write_typed_object(p, opts.as_ref());
            })));
            Ok(())
        });
    }
    // getAuthToken(response, account, authTokenType, notifyOnAuthFailure, expectActivityLaunch, options)
    add!("getAuthToken", |s, d, _r| {
        let (resp, acc, ty, _notify, _expect, opts) = (t(d.read_strong_binder())?, account_arg(d)?, t(d.read_string16())?.unwrap_or_default(), t(d.read_bool())?, t(d.read_bool())?, bundle_arg(d)?);
        let (uid, _) = caller();
        let user = user_of(uid);
        let Some(a) = s.authenticator_of(&acc.account_type, user) else {
            if let Some(c) = resp {
                respond_error(&c, ERROR_CODE_BAD_ARGUMENTS, &format!("no authenticator for account type {}", acc.account_type));
            }
            return Ok(());
        };
        // `permissionIsGranted`: the authenticator's own app and privileged system apps get a token without a grant (the grant dialog
        // for everybody else is not implemented, docs/GOOGLE.md)
        if !s.token_access(uid, &acc.account_type) {
            if let Some(c) = resp {
                respond_error(&c, ERROR_CODE_BAD_REQUEST, "no grant for this account's auth tokens");
            }
            return Ok(());
        }
        // a cached token of an authenticator without custom tokens answers at once
        if !a.custom_tokens {
            let cached = s.accounts.lock().unwrap().iter().find(|x| x.name == acc.name && x.account_type == acc.account_type).and_then(|x| x.tokens.get(&ty).cloned());
            if let (Some(tok), Some(c)) = (cached, &resp) {
                let mut b = Bundle::new();
                b.put("authtoken", Value::String(tok));
                b.put("authAccount", Value::String(acc.name.clone()));
                b.put("accountType", Value::String(acc.account_type.clone()));
                respond_result(c, &b);
                return Ok(());
            }
        }
        let (acc2, ty2, custom) = (acc.clone(), ty.clone(), a.custom_tokens);
        let post: PostProcess = Box::new(move |me, b| {
            if custom {
                return;
            }
            if let Some(Value::String(tok)) = b.get("authtoken") {
                let mut list = me.accounts.lock().unwrap();
                if let Some(x) = AccountService::find(&mut list, &acc2.name, &acc2.account_type) {
                    x.tokens.insert(ty2.clone(), tok.clone());
                }
                me.save(&list);
            }
        });
        let acc3 = acc.clone();
        s.through_authenticator(&acc.account_type, user, resp, Some(post), Box::new(move |auth, resp| auth_call(auth, auth::GET_AUTH_TOKEN, |p| {
            p.write_strong_binder(Some(resp));
            acc3.write_typed(p);
            p.write_string16(Some(&ty));
            write_typed_object(p, opts.as_ref());
        })));
        Ok(())
    });
    for (name, code) in [("updateCredentials", auth::UPDATE_CREDENTIALS), ("startUpdateCredentialsSession", auth::START_UPDATE_CREDENTIALS_SESSION)] {
        add!(name, move |s, d, _r| {
            let (resp, acc, tok, _expect, opts) = (t(d.read_strong_binder())?, account_arg(d)?, t(d.read_string16())?, t(d.read_bool())?, bundle_arg(d)?);
            let user = user_of(caller().0);
            let a2 = acc.clone();
            s.through_authenticator(&acc.account_type, user, resp, None, Box::new(move |auth, resp| auth_call(auth, code, |p| {
                p.write_strong_binder(Some(resp));
                a2.write_typed(p);
                p.write_string16(tok.as_deref());
                write_typed_object(p, opts.as_ref());
            })));
            Ok(())
        });
    }
    add!("confirmCredentialsAsUser", |s, d, _r| {
        let (resp, acc, opts, _expect, user) = (t(d.read_strong_binder())?, account_arg(d)?, bundle_arg(d)?, t(d.read_bool())?, t(d.read_i32())?);
        let a2 = acc.clone();
        s.through_authenticator(&acc.account_type, user, resp, None, Box::new(move |auth, resp| auth_call(auth, auth::CONFIRM_CREDENTIALS, |p| {
            p.write_strong_binder(Some(resp));
            a2.write_typed(p);
            write_typed_object(p, opts.as_ref());
        })));
        Ok(())
    });
    add!("editProperties", |s, d, _r| {
        let (resp, ty, _expect) = (t(d.read_strong_binder())?, t(d.read_string16())?.unwrap_or_default(), t(d.read_bool())?);
        let user = user_of(caller().0);
        let ty2 = ty.clone();
        s.through_authenticator(&ty, user, resp, None, Box::new(move |auth, resp| auth_call(auth, auth::EDIT_PROPERTIES, |p| {
            p.write_strong_binder(Some(resp));
            p.write_string16(Some(&ty2));
        })));
        Ok(())
    });
    add!("getAuthTokenLabel", |s, d, _r| {
        let (resp, ty, tok) = (t(d.read_strong_binder())?, t(d.read_string16())?.unwrap_or_default(), t(d.read_string16())?);
        let user = user_of(caller().0);
        s.through_authenticator(&ty, user, resp, None, Box::new(move |auth, resp| auth_call(auth, auth::GET_AUTH_TOKEN_LABEL, |p| {
            p.write_strong_binder(Some(resp));
            p.write_string16(tok.as_deref());
        })));
        Ok(())
    });
    add!("isCredentialsUpdateSuggested", |s, d, _r| {
        let (resp, acc, status) = (t(d.read_strong_binder())?, account_arg(d)?, t(d.read_string16())?);
        let user = user_of(caller().0);
        let a2 = acc.clone();
        s.through_authenticator(&acc.account_type, user, resp, None, Box::new(move |auth, resp| auth_call(auth, auth::IS_CREDENTIALS_UPDATE_SUGGESTED, |p| {
            p.write_strong_binder(Some(resp));
            a2.write_typed(p);
            p.write_string16(status.as_deref());
        })));
        Ok(())
    });
    add!("finishSessionAsUser", |s, d, _r| {
        let (resp, session, _expect, _app_info, user) = (t(d.read_strong_binder())?, bundle_arg(d)?, t(d.read_bool())?, bundle_arg(d)?, t(d.read_i32())?);
        let ty = session.as_ref().and_then(|b| b.get_string("accountType").map(|s| s.to_string())).unwrap_or_default();
        let ty2 = ty.clone();
        s.through_authenticator(&ty, user, resp, None, Box::new(move |auth, resp| auth_call(auth, auth::FINISH_SESSION, |p| {
            p.write_strong_binder(Some(resp));
            p.write_string16(Some(&ty2));
            write_typed_object(p, session.as_ref());
        })));
        Ok(())
    });
    add!("hasFeatures", |s, d, _r| {
        let (resp, acc, feats, user, _op) = (t(d.read_strong_binder())?, account_arg(d)?, strings(d)?, t(d.read_i32())?, t(d.read_string16())?);
        let a2 = acc.clone();
        s.through_authenticator(&acc.account_type, user, resp, None, Box::new(move |auth, resp| auth_call(auth, auth::HAS_FEATURES, |p| {
            p.write_strong_binder(Some(resp));
            a2.write_typed(p);
            write_string_array(p, &feats);
        })));
        Ok(())
    });
    // getAccountsByFeatures(response, accountType, features, opPackageName): without features it is `getAccounts` as a Bundle
    add!("getAccountsByFeatures", |s, d, _r| {
        let (resp, ty, feats, _op) = (t(d.read_strong_binder())?, t(d.read_string16())?.unwrap_or_default(), strings(d)?, t(d.read_string16())?);
        let (uid, _) = caller();
        let mine: Vec<Acc> = s.accounts_of(Some(&ty)).into_iter().filter(|a| s.can_see(uid, None, a)).collect();
        let Some(c) = resp else { return Ok(()) };
        if feats.is_empty() {
            respond_result(&c, &accounts_bundle(&mine));
            return Ok(());
        }
        // ask the authenticator about each account in turn
        let (s2, user) = (s.clone(), user_of(uid));
        std::thread::spawn(move || {
            let mut keep = vec![];
            for a in mine {
                let (tx, rx) = std::sync::mpsc::channel::<bool>();
                let (acc, feats) = (AccountId { name: a.name.clone(), account_type: a.account_type.clone() }, feats.clone());
                let client = SpIBinder::new_local(rbbinder::binder::FnService {
                    descriptor: RESPONSE_DESCRIPTOR.into(),
                    f: {
                        let tx = Mutex::new(tx);
                        move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                            if d.enforce_interface(RESPONSE_DESCRIPTOR) {
                                let ok = code == 1 && read_typed_object::<Bundle>(d).ok().flatten().is_some_and(|b| b.get_bool_or("booleanResult", false));
                                let _ = tx.lock().unwrap().send(ok);
                            }
                            0
                        }
                    },
                });
                let ty = acc.account_type.clone();
                s2.through_authenticator(&ty, user, Some(client), None, Box::new(move |auth, resp| auth_call(auth, auth::HAS_FEATURES, |p| {
                    p.write_strong_binder(Some(resp));
                    acc.write_typed(p);
                    write_string_array(p, &feats);
                })));
                if rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap_or(false) {
                    keep.push(a);
                }
            }
            respond_result(&c, &accounts_bundle(&keep));
        });
        Ok(())
    });
    f
}

fn accounts_bundle(list: &[Acc]) -> Bundle {
    let vals: Vec<Option<ParcelableValue>> = list.iter().map(|a| Some(account_value(&AccountId { name: a.name.clone(), account_type: a.account_type.clone() }))).collect();
    let mut b = Bundle::new();
    b.put("accounts", Value::ParcelableArray(vals));
    b
}

// ---- the registry: authenticators from the package manager -----------------------------------------------------------------

/// A package that declares an authenticator service: (package, app id, [(service class, its meta-data)], APK path).
pub type Candidate = (String, i32, Vec<(String, Vec<rbpm::model::MetaData>)>, String);

/// The packages with an `android.accounts.AccountAuthenticator` service (cheap: under the package manager's lock).
pub fn authenticator_candidates(pm: &rbpm::pm::PackageManager) -> Vec<Candidate> {
    pm.package_settings()
        .filter(|ps| ps.user_state(0).installed)
        .filter_map(|ps| {
            let pkg = ps.pkg.as_ref()?;
            let svcs: Vec<(String, Vec<rbpm::model::MetaData>)> = pkg
                .services
                .iter()
                .filter(|s| s.c.intent_filters.iter().any(|f| f.actions.iter().any(|a| a == AUTHENTICATOR_ACTION)))
                .map(|s| (s.c.name.clone(), s.c.meta_data.clone()))
                .collect();
            (!svcs.is_empty()).then(|| (ps.name.clone(), ps.app_id, svcs, pkg.apks.first().map(|a| a.path.clone()).unwrap_or_default()))
        })
        .collect()
}

/// Reads the `android.accounts.AccountAuthenticator` meta-data XML of each candidate from its APK (`rbapk`; slow for a big APK: not under a lock).
pub fn read_authenticators(packages: Vec<Candidate>) -> Vec<AuthType> {
    use rbapk::Value as XV;
    let mut out = vec![];
    let cfg = rbapk::Config::phone(480, 36);
    for (package, app_id, svcs, apk_path) in packages {
        let Ok(apk) = rbapk::Apk::open(&apk_path) else { continue };
        let Ok(Some(table)) = apk.resources() else { continue };
        for (class, meta) in svcs {
            let Some(rbpm::model::MetaValue::Int(res)) = meta.iter().find(|m| m.name == AUTHENTICATOR_ACTION).map(|m| m.value.clone()) else { continue };
            let custom_tokens = meta.iter().any(|m| m.name == "android.accounts.AccountAuthenticator.customTokens" && matches!(m.value, rbpm::model::MetaValue::Bool(true) | rbpm::model::MetaValue::Int(1)));
            let Some(file) = table.file_path(res as u32, &cfg) else { continue };
            let Ok(doc) = apk.xml(&file) else { continue };
            let root = &doc.root;
            let Some(ty) = root.android("accountType").and_then(|a| a.string()).map(|s| s.to_string()) else { continue };
            let res_attr = |n: &str| match root.android(n).map(|a| &a.value) {
                Some(XV::Reference(r)) | Some(XV::DynamicReference(r)) => *r as i32,
                _ => 0,
            };
            out.push(AuthType {
                account_type: ty,
                package: package.clone(),
                class,
                uid: app_id,
                label: res_attr("label"),
                icon: res_attr("icon"),
                small_icon: res_attr("smallIcon"),
                preferences: res_attr("accountPreferences"),
                custom_tokens: custom_tokens || matches!(root.android("customTokens").map(|a| &a.value), Some(XV::Bool(true))),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        types: Vec<AuthType>,
        perms: Vec<(i32, &'static str)>,
        sent: Mutex<Vec<String>>,
    }
    impl AccountEnv for Env {
        fn authenticators(&self, _u: i32) -> Vec<AuthType> {
            self.types.clone()
        }
        fn has_permission(&self, uid: i32, p: &str) -> bool {
            self.perms.iter().any(|(u, q)| *u == uid && *q == p)
        }
        fn bind(&self, _a: &AuthType, _u: i32, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
            done(None)
        }
        fn unbind(&self, _a: &AuthType, _u: i32) {}
        fn broadcast(&self, a: &str, _u: i32) {
            self.sent.lock().unwrap().push(a.to_string());
        }
        fn is_privileged(&self, uid: i32) -> bool {
            uid == 10070
        }
    }

    fn svc() -> (Arc<AccountService>, Arc<Env>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rbacc-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let path = dir.join("accounts.json");
        let s = AccountService::new(path.clone());
        let e = Arc::new(Env {
            types: vec![AuthType { account_type: "com.google".into(), package: "com.google.android.gms".into(), class: "X".into(), uid: 10050, label: 1, icon: 2, small_icon: 3, preferences: 4, custom_tokens: true }],
            perms: vec![(10060, "android.permission.GET_ACCOUNTS")],
            sent: Mutex::new(vec![]),
        });
        s.set_env(e.clone());
        (s, e, path)
    }

    #[test]
    fn privileged_apps_get_tokens_without_a_grant_and_ordinary_apps_do_not() {
        let (s, _e, _path) = svc();
        assert!(s.token_access(10050, "com.google"), "the authenticator's own app");
        assert!(s.token_access(1000, "com.google"), "the system");
        assert!(s.token_access(10070, "com.google"), "a priv-app (Play Store)");
        assert!(!s.token_access(10061, "com.google"), "an ordinary app holds no grant");
    }

    #[test]
    fn only_the_authenticators_app_adds_and_others_need_the_permission_to_see() {
        let (s, e, path) = svc();
        let a = AccountId { name: "me@example.org".into(), account_type: "com.google".into() };
        assert!(!s.add_explicitly(10061, &a, None, None, &BTreeMap::new()), "somebody else's account type");
        assert!(s.add_explicitly(10050, &a, Some("pw".into()), None, &BTreeMap::new()));
        assert!(!s.add_explicitly(10050, &a, None, None, &BTreeMap::new()), "duplicate");
        assert_eq!(e.sent.lock().unwrap().len(), 2, "LOGIN_ACCOUNTS_CHANGED + VISIBLE_ACCOUNTS_CHANGED");
        let acc = s.accounts_of(Some("com.google"));
        assert!(s.can_see(10050, None, &acc[0]));
        assert!(s.can_see(10060, None, &acc[0]), "GET_ACCOUNTS");
        assert!(!s.can_see(10061, None, &acc[0]));
        // persisted
        let again = AccountService::new(path.clone());
        assert_eq!(again.accounts_of(None)[0].password.as_deref(), Some("pw"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn account_parcel_round_trip() {
        let a = AccountId { name: "n".into(), account_type: "t".into() };
        let mut p = Parcel::new();
        a.write_typed(&mut p);
        p.set_data_position(0).unwrap();
        assert_eq!(AccountId::read(&mut p).unwrap(), Some(a));
    }
}
