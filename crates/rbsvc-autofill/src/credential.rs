//! The credential service (`credential`, `android.credentials.ICredentialManager`): apps' `CredentialManager.getCredential` /
//! `createCredential` routed to the enabled `CredentialProviderService` apps and to the Rubisco providers, with the selector in the shell.
//!
//! Flow of `getCredential` (docs/core/autofill.md section 8):
//! 1. `executeGetCredential(request, callback, callingPackage)`: the request is parsed, the enabled providers are asked
//!    (`ICredentialProviderService.onBeginGetCredential`: each answers entries with a `Slice` and a `PendingIntent`), passwords are also
//!    looked up in the Rubisco providers.
//! 2. The entries go to the shell's selector (`com.rubisco.Shell.Prompt.RequestCredential`), the user picks one.
//! 3. An Android entry's `PendingIntent` is sent with a fill-in intent that carries the provider's `GetCredentialRequest` (the real
//!    `CredentialManagerUi` does this from the selector activity); the provider's activity does its own unlock / biometric UI and finishes
//!    with `EXTRA_GET_CREDENTIAL_RESPONSE`; `rbtask`'s result observer hands the finished activity back and the app's
//!    `IGetCredentialCallback.onResponse` is called. A Rubisco entry is filled by the provider (its own UI) and answered as a
//!    `PasswordCredential` (`androidx.credentials.BUNDLE_KEY_ID` / `BUNDLE_KEY_PASSWORD`).
//!
//! Limits: `executePrepareGetCredential` and `getCandidateCredentials` answer `onError`; the provider list for Settings is empty; credential
//! descriptions (`registerCredentialDescription`) are accepted and ignored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use rbabi_intent::{Bundle, ComponentName, Intent, ParcelableValue, Value as BValue};
use rbautofill::credman::*;
use rbautofill::model::{FieldKind, Handle};
use rbautofill::provider::*;
use rbautofill::{CredQuery, ClassifiedField};
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{calling_uid, DeathRecipient, PResult, Parcel, Parcelable, Remotable, SpIBinder, FIRST_CALL_TRANSACTION as F, FLAG_ONEWAY};
use rbsvc_ime::wire::{read_text, write_text};

use crate::handles::Handles;
use crate::slice::*;
use crate::traits::*;

pub const DESCRIPTOR: &str = "android.credentials.ICredentialManager";
pub const SERVICE_NAME: &str = "credential";
pub const PROVIDER_ACTION: &str = "android.service.credentials.CredentialProviderService";
pub const PROVIDER_DESCRIPTOR: &str = "android.service.credentials.ICredentialProviderService";
const GET_CALLBACK: &str = "android.service.credentials.IBeginGetCredentialCallback";
const CREATE_CALLBACK: &str = "android.service.credentials.IBeginCreateCredentialCallback";
pub const EXTRA_REQUEST_ID: &str = "com.rubisco.credman.REQUEST_ID";
pub const EXTRA_GET_CREDENTIAL_REQUEST: &str = "android.service.credentials.extra.GET_CREDENTIAL_REQUEST";
pub const EXTRA_CREATE_CREDENTIAL_REQUEST: &str = "android.service.credentials.extra.CREATE_CREDENTIAL_REQUEST";
/// `CredentialProviderService.EXTRA_GET_CREDENTIAL_EXCEPTION`: a `Serializable` `GetCredentialException` (the provider's activity says why it has no credential).
pub const EXTRA_GET_CREDENTIAL_EXCEPTION: &str = "android.service.credentials.extra.GET_CREDENTIAL_EXCEPTION";
pub const EXTRA_GET_CREDENTIAL_RESPONSE: &str = "android.service.credentials.extra.GET_CREDENTIAL_RESPONSE";
pub const EXTRA_CREATE_CREDENTIAL_RESPONSE: &str = "android.service.credentials.extra.CREATE_CREDENTIAL_RESPONSE";
/// `PublicKeyCredential.TYPE_PUBLIC_KEY_CREDENTIAL` (passkeys: not served by the system providers here).
pub const TYPE_PUBLIC_KEY: &str = "androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL";
pub const STORE_KEY_ENABLED: &str = "credential_providers";
pub const STORE_KEY_PRIMARY: &str = "credential_primary_providers";
/// `androidx.credentials.PasswordCredential`'s bundle keys.
pub const BUNDLE_KEY_ID: &str = "androidx.credentials.BUNDLE_KEY_ID";
pub const BUNDLE_KEY_PASSWORD: &str = "androidx.credentials.BUNDLE_KEY_PASSWORD";
const RESULT_OK: i32 = -1;

pub mod code {
    use super::F;
    pub const EXECUTE_GET_CREDENTIAL: u32 = F;
    pub const EXECUTE_PREPARE_GET_CREDENTIAL: u32 = F + 1;
    pub const EXECUTE_CREATE_CREDENTIAL: u32 = F + 2;
    pub const GET_CANDIDATE_CREDENTIALS: u32 = F + 3;
    pub const CLEAR_CREDENTIAL_STATE: u32 = F + 4;
    pub const SET_ENABLED_PROVIDERS: u32 = F + 5;
    pub const REGISTER_CREDENTIAL_DESCRIPTION: u32 = F + 6;
    pub const UNREGISTER_CREDENTIAL_DESCRIPTION: u32 = F + 7;
    pub const IS_ENABLED_CREDENTIAL_PROVIDER_SERVICE: u32 = F + 8;
    pub const GET_CREDENTIAL_PROVIDER_SERVICES: u32 = F + 9;
    pub const GET_CREDENTIAL_PROVIDER_SERVICES_FOR_TESTING: u32 = F + 10;
    pub const IS_SERVICE_ENABLED: u32 = F + 11;
}

// ---------------------------------------------------------------------------------------------------------------
// parcels
// ---------------------------------------------------------------------------------------------------------------

/// `android.credentials.CredentialOption`.
#[derive(Clone, Debug)]
pub struct OptionWire {
    pub type_: String,
    pub retrieval: Bundle,
    pub query: Bundle,
    pub system_required: bool,
    pub allowed: Vec<(String, String)>,
}

fn read_bundle(p: &mut Parcel) -> PResult<Bundle> {
    Ok(Bundle::read_nullable(p).map_err(|_| BAD_VALUE)?.unwrap_or_default())
}

/// `Parcel.readArraySet` of `ComponentName`s.
fn read_allowed(p: &mut Parcel) -> PResult<Vec<(String, String)>> {
    let n = p.read_i32()?;
    let mut v = Vec::new();
    if n > 0 {
        if n > 256 {
            return Err(BAD_VALUE);
        }
        let reg = rbabi_intent::ClassRegistry::global();
        for _ in 0..n {
            match BValue::read_with(p, &reg).map_err(|_| BAD_VALUE)? {
                BValue::Parcelable(pv) if pv.is::<ComponentName>() => {
                    let c: ComponentName = pv.decode().map_err(|_| BAD_VALUE)?;
                    v.push((c.package_name().to_string(), c.class_name().to_string()));
                }
                _ => {}
            }
        }
    }
    Ok(v)
}

pub fn read_option(p: &mut Parcel) -> PResult<OptionWire> {
    let type_ = p.read_string8()?.unwrap_or_default();
    let retrieval = read_bundle(p)?;
    let query = read_bundle(p)?;
    let system_required = p.read_bool()?;
    let allowed = read_allowed(p)?;
    Ok(OptionWire { type_, retrieval, query, system_required, allowed })
}

pub fn write_option(p: &mut Parcel, o: &OptionWire) {
    p.write_string8(Some(&o.type_));
    o.retrieval.write_to_parcel(p);
    o.query.write_to_parcel(p);
    p.write_bool(o.system_required);
    p.write_i32(0); // allowed providers: none
}

#[derive(Clone, Debug)]
pub struct GetReqWire {
    pub options: Vec<OptionWire>,
    pub data: Bundle,
    pub always_send_app_info: bool,
    pub origin: Option<String>,
}

/// `GetCredentialRequest.<init>(Parcel)`.
pub fn read_get_request(p: &mut Parcel) -> PResult<GetReqWire> {
    let n = p.read_i32()?;
    if !(0..=64).contains(&n) {
        return Err(BAD_VALUE);
    }
    let mut options = Vec::new();
    for _ in 0..n {
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        options.push(read_option(p)?);
    }
    let data = read_bundle(p)?;
    let always_send_app_info = p.read_bool()?;
    let origin = p.read_string8()?;
    Ok(GetReqWire { options, data, always_send_app_info, origin })
}

#[derive(Clone, Debug)]
pub struct CreateReqWire {
    pub type_: String,
    pub data: Bundle,
    pub query: Bundle,
    pub system_required: bool,
    pub origin: Option<String>,
}

/// `CreateCredentialRequest.<init>(Parcel)`.
pub fn read_create_request(p: &mut Parcel) -> PResult<CreateReqWire> {
    let type_ = p.read_string8()?.unwrap_or_default();
    let data = read_bundle(p)?;
    let query = read_bundle(p)?;
    let system_required = p.read_bool()?;
    let _always = p.read_bool()?;
    let origin = p.read_string8()?;
    Ok(CreateReqWire { type_, data, query, system_required, origin })
}

/// `CallingAppInfo.writeToParcel`: package, typed `SigningInfo`, origin.
pub fn write_calling_app_info(p: &mut Parcel, package: &str, certs: &[Vec<u8>], origin: Option<&str>) {
    p.write_string8(Some(package));
    if certs.is_empty() {
        p.write_i32(0);
    } else {
        p.write_i32(1);
        rbabi_pm::SigningInfo(rbabi_pm::SigningDetails::new(certs, 3, None)).write_to_parcel(p);
    }
    p.write_string8(origin);
}

/// `BeginGetCredentialRequest.writeToParcel`: typed `CallingAppInfo`, typed list of `BeginGetCredentialOption`.
pub fn write_begin_get_request(p: &mut Parcel, package: &str, certs: &[Vec<u8>], origin: Option<&str>, options: &[(String, Bundle, String)]) {
    p.write_i32(1); // the request itself (`writeTypedObject`)
    p.write_i32(1); // its `CallingAppInfo` (`writeTypedObject`)
    write_calling_app_info(p, package, certs, origin);
    p.write_i32(options.len() as i32);
    for (ty, query, id) in options {
        p.write_i32(1);
        p.write_string8(Some(ty));
        query.write_to_parcel(p);
        p.write_string8(Some(id));
    }
}

/// `BeginCreateCredentialRequest.writeToParcel`: typed `CallingAppInfo`, type, data bundle.
pub fn write_begin_create_request(p: &mut Parcel, package: &str, certs: &[Vec<u8>], origin: Option<&str>, ty: &str, query: &Bundle) {
    p.write_i32(1); // the request itself (`writeTypedObject`)
    p.write_i32(1); // its `CallingAppInfo` (`writeTypedObject`)
    write_calling_app_info(p, package, certs, origin);
    p.write_string8(Some(ty));
    query.write_to_parcel(p);
}

/// `android.service.credentials.GetCredentialRequest.writeToParcel`: typed `CallingAppInfo`, typed list of `CredentialOption`.
pub fn service_get_request(package: &str, certs: &[Vec<u8>], origin: Option<&str>, options: &[&OptionWire]) -> ParcelableValue {
    let mut p = Parcel::new();
    p.write_i32(1);
    write_calling_app_info(&mut p, package, certs, origin);
    p.write_i32(options.len() as i32);
    for o in options {
        p.write_i32(1);
        write_option(&mut p, o);
    }
    ParcelableValue::from_bytes("android.service.credentials.GetCredentialRequest", p.data().to_vec()).expect("no binders in a request")
}

/// `android.service.credentials.CreateCredentialRequest.writeToParcel`: typed `CallingAppInfo`, type, typed `Bundle`.
pub fn service_create_request(package: &str, certs: &[Vec<u8>], origin: Option<&str>, ty: &str, data: &Bundle) -> ParcelableValue {
    let mut p = Parcel::new();
    p.write_i32(1);
    write_calling_app_info(&mut p, package, certs, origin);
    p.write_string8(Some(ty));
    p.write_i32(1);
    data.write_to_parcel(&mut p);
    ParcelableValue::from_bytes("android.service.credentials.CreateCredentialRequest", p.data().to_vec()).expect("no binders in a request")
}

fn read_list_of<T>(p: &mut Parcel, f: impl Fn(&mut Parcel) -> PResult<T>) -> PResult<Vec<T>> {
    // `ParceledListSlice` as a parcelable: class name (null = none), count, the element class, `1` + element each
    if p.read_string16()?.is_none() {
        return Ok(Vec::new());
    }
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(Vec::new());
    }
    if n > 4096 {
        return Err(BAD_VALUE);
    }
    p.read_string16()?;
    let mut v = Vec::new();
    while (v.len() as i32) < n {
        if p.read_i32()? == 0 {
            break;
        }
        v.push(f(p)?);
    }
    if (v.len() as i32) < n {
        let retriever = p.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
        while (v.len() as i32) < n {
            let mut d = Parcel::new();
            d.write_i32(v.len() as i32);
            let mut r = retriever.transact(F, &d, 0)?;
            rbbinder::Status::read_header(&mut r).map_err(|_| BAD_VALUE)?;
            let before = v.len();
            while (v.len() as i32) < n && r.read_i32()? != 0 {
                v.push(f(&mut r)?);
            }
            if v.len() == before {
                return Err(BAD_VALUE);
            }
        }
    }
    Ok(v)
}

/// What a provider's `Slice` says about an entry.
#[derive(Clone, Debug)]
pub struct SliceEntry {
    pub title: String,
    pub subtitle: String,
    pub intent: Option<SpIBinder>,
}

/// androidx.credentials' slice hints (`PasswordCredentialEntry`, `PublicKeyCredentialEntry`, `CustomCredentialEntry`, `CreateEntry`, `Action`,
/// `AuthenticationAction`): the text of an item is told by its hint, not by its place (an entry also carries the auto-select flag
/// ("false"), the option id and the type's display name as texts, and a null subtitle is simply absent).
const TITLE_HINTS: &[&str] = &["SLICE_HINT_USER_NAME", "SLICE_HINT_TITLE", "HINT_ACTION_TITLE", "SLICE_HINT_USER_PROVIDER_ACCOUNT_NAME"];
const SUBTITLE_HINTS: &[&str] = &["SLICE_HINT_CREDENTIAL_TYPE_DISPLAY_NAME", "SLICE_HINT_SUBTITLE", "HINT_ACTION_SUBTEXT", "SLICE_HINT_NOTE"];
const HIDDEN_HINTS: &[&str] = &[
    "SLICE_HINT_AUTO_ALLOWED",
    "SLICE_HINT_AUTO_SELECT_ALLOWED",
    "SLICE_HINT_AUTO_SELECT_FROM_OPTION",
    "SLICE_HINT_OPTION_ID",
    "SLICE_HINT_TYPE_DISPLAY_NAME",
    "SLICE_HINT_LAST_USED_TIME_MILLIS",
    "SLICE_HINT_CREDENTIAL_COUNT_INFORMATION",
    "SLICE_HINT_DEFAULT_ICON_RES_ID",
];

fn has_hint(hints: &[String], names: &[&str]) -> bool {
    hints.iter().any(|h| names.iter().any(|n| h.rsplit('.').next() == Some(n)))
}

pub fn entry_of_slice(s: &SliceTree) -> SliceEntry {
    let items = s.text_items();
    let by_hint = |names: &[&str]| items.iter().find(|(h, _, _)| has_hint(h, names)).map(|(_, _, t)| t.clone());
    let (title, subtitle) = (by_hint(TITLE_HINTS), by_hint(SUBTITLE_HINTS));
    let (title, subtitle) = if title.is_some() || subtitle.is_some() {
        (title.unwrap_or_default(), subtitle.unwrap_or_default())
    } else {
        // no known hints (a provider that builds its own slices): the shown texts in order, the flags and ids left out
        let shown: Vec<&String> = items.iter().filter(|(h, _, _)| !has_hint(h, HIDDEN_HINTS)).map(|(_, _, t)| t).collect();
        (shown.first().map(|t| (*t).clone()).unwrap_or_default(), shown.get(1).map(|t| (*t).clone()).unwrap_or_default())
    };
    SliceEntry { title, subtitle, intent: s.first_action() }
}

fn read_typed_slice(p: &mut Parcel) -> PResult<Option<SliceTree>> {
    if p.read_i32()? == 0 { Ok(None) } else { read_slice(p).map(Some) }
}

/// `BeginGetCredentialResponse`: `(entries (type, option id, slice), authentication entries, actions, remote entry)`.
#[derive(Clone, Debug, Default)]
pub struct BeginGetResponse {
    pub credentials: Vec<(String, Option<String>, SliceEntry)>,
    pub authentication: Vec<SliceEntry>,
    pub actions: Vec<SliceEntry>,
    pub remote: Option<SliceEntry>,
}

pub fn read_begin_get_response(p: &mut Parcel) -> PResult<BeginGetResponse> {
    let credentials = read_list_of(p, |p| {
        let ty = p.read_string8()?.unwrap_or_default();
        let s = read_typed_slice(p)?.unwrap_or_default();
        let id = p.read_string8()?;
        Ok((ty, id, entry_of_slice(&s)))
    })?;
    let authentication = read_list_of(p, |p| Ok(entry_of_slice(&read_typed_slice(p)?.unwrap_or_default())))?;
    let actions = read_list_of(p, |p| Ok(entry_of_slice(&read_typed_slice(p)?.unwrap_or_default())))?;
    let remote = read_typed_slice(p)?.map(|s| entry_of_slice(&s));
    Ok(BeginGetResponse { credentials, authentication, actions, remote })
}

#[derive(Clone, Debug, Default)]
pub struct BeginCreateResponse {
    pub entries: Vec<SliceEntry>,
    pub remote: Option<SliceEntry>,
}

pub fn read_begin_create_response(p: &mut Parcel) -> PResult<BeginCreateResponse> {
    let entries = read_list_of(p, |p| Ok(entry_of_slice(&read_typed_slice(p)?.unwrap_or_default())))?;
    let remote = read_typed_slice(p)?.map(|s| entry_of_slice(&s));
    Ok(BeginCreateResponse { entries, remote })
}

// ---------------------------------------------------------------------------------------------------------------
// the callbacks of the provider and of the app
// ---------------------------------------------------------------------------------------------------------------

enum ProviderAnswer {
    Get(Parcel),
    Create(Parcel),
    Failure(String),
}

/// `IBeginGetCredentialCallback` / `IBeginCreateCredentialCallback`: `onSuccess` 1, `onFailure` 2, `onCancellable` 3.
struct ProviderCallback {
    descriptor: &'static str,
    create: bool,
    on_answer: Arc<dyn Fn(ProviderAnswer) + Send + Sync>,
}

impl Remotable for ProviderCallback {
    fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        if !data.enforce_interface(self.descriptor) {
            return PERMISSION_DENIED;
        }
        match code {
            c if c == F => {
                // onSuccess(in Response): typed object
                if data.read_i32().unwrap_or(0) == 0 {
                    (self.on_answer)(ProviderAnswer::Failure("empty response".into()));
                } else {
                    let rest = data.data_size() - data.data_position();
                    let mut body = Parcel::new();
                    if body.append_from(data, data.data_position(), rest).is_ok() {
                        body.rewind();
                        (self.on_answer)(if self.create { ProviderAnswer::Create(body) } else { ProviderAnswer::Get(body) });
                    } else {
                        (self.on_answer)(ProviderAnswer::Failure("unreadable response".into()));
                    }
                }
            }
            c if c == F + 1 => {
                let t = data.read_string16().ok().flatten().unwrap_or_default();
                (self.on_answer)(ProviderAnswer::Failure(t));
            }
            c if c == F + 2 => {}
            _ => return UNKNOWN_TRANSACTION,
        }
        OK
    }
}

/// `android.os.ICancellationSignal` handed back to the app (`cancel` = code 1).
struct CancelSignal {
    on_cancel: Arc<dyn Fn() + Send + Sync>,
}

impl Remotable for CancelSignal {
    fn descriptor(&self) -> String {
        "android.os.ICancellationSignal".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        if !data.enforce_interface("android.os.ICancellationSignal") {
            return PERMISSION_DENIED;
        }
        if code == F {
            (self.on_cancel)();
            OK
        } else {
            UNKNOWN_TRANSACTION
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the service
// ---------------------------------------------------------------------------------------------------------------

/// The shell's selector.
pub trait ShellCredentials: Send + Sync {
    fn show(&self, req: ReqId, package: &str, kind: ReqKind, entries: &[EntryView]);
    fn hide(&self, req: ReqId);
}

/// Sends the `PendingIntent` of an entry (`IIntentSender.send`) with a fill-in intent.
pub trait EntryLauncher: Send + Sync {
    fn launch(&self, sender: &SpIBinder, fill_in: &Intent) -> bool;
}

pub struct CredHooks {
    pub pkg: Arc<dyn PackageEnv>,
    pub binder: Arc<dyn ServiceBinder>,
    pub shell: Arc<dyn ShellCredentials>,
    pub launcher: Arc<dyn EntryLauncher>,
    pub rubisco: Option<Arc<dyn CredentialProviders>>,
    pub store: Arc<dyn StateStore>,
    /// The signing certificates (DER) of a package, for `CallingAppInfo`.
    pub signing: Arc<dyn Fn(&str) -> Vec<Vec<u8>> + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub spawn_ticker: bool,
}

enum Ctx {
    Get(GetReqWire),
    Create(CreateReqWire),
}

struct ReqCtx {
    ctx: Ctx,
    callback: SpIBinder,
    package: String,
    origin: Option<String>,
    /// The ids given to the options sent to providers (`BeginGetCredentialOption.getId`).
    answer: Option<Parcel>,
}

pub struct CredentialSvc {
    core: Mutex<CredCore>,
    reqs: Mutex<HashMap<ReqId, ReqCtx>>,
    pub handles: Handles,
    hooks: CredHooks,
    conns: Mutex<HashMap<(String, String), SpIBinder>>,
    weak: Weak<CredentialSvc>,
    log: Mutex<Vec<String>>,
    /// Ids of entries per request (the order of `Show`), to map the user's pick back.
    last: Mutex<HashMap<ReqId, Vec<Entry>>>,
    /// The entry activity running per provider package (request, since): a second launch of the same provider's activity while it runs is MERGED into it
    /// by the task manager (microG's `SignInProxyActivity` is a single instance) and its request's extras are lost, so it waits for this one.
    launched: Mutex<HashMap<String, (ReqId, Instant)>>,
    /// Entry launches waiting for a running activity of the same provider package.
    waiting: Mutex<Vec<(ReqId, Entry, Instant)>>,
}

/// How long a running entry activity holds back the next launch of the same provider (a user can leave a sign-in open).
const ENTRY_ACTIVITY_HOLD: Duration = Duration::from_secs(120);

impl CredentialSvc {
    pub fn new(hooks: CredHooks) -> Arc<CredentialSvc> {
        let spawn = hooks.spawn_ticker;
        let svc = Arc::new_cyclic(|w| CredentialSvc {
            core: Mutex::new(CredCore::default()),
            reqs: Mutex::new(HashMap::new()),
            handles: Handles::new(),
            hooks,
            conns: Mutex::new(HashMap::new()),
            weak: w.clone(),
            log: Mutex::new(Vec::new()),
            last: Mutex::new(HashMap::new()),
            launched: Mutex::new(HashMap::new()),
            waiting: Mutex::new(Vec::new()),
        });
        if spawn {
            let w = Arc::downgrade(&svc);
            std::thread::Builder::new()
                .name("rbcredman-tick".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(500));
                    let Some(s) = w.upgrade() else { return };
                    s.tick();
                })
                .ok();
        }
        svc
    }

    pub fn binder(self: &Arc<Self>) -> SpIBinder {
        SpIBinder::new_local(CredentialBinder { svc: self.clone() })
    }

    pub fn log_lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn note(&self, m: String) {
        if std::env::var_os("RB_AUTOFILL_LOG").is_some() {
            eprintln!("rbserver: credential: {m}");
        }
        let mut l = self.log.lock().unwrap();
        if l.len() > 300 {
            l.drain(..150);
        }
        l.push(m);
    }

    fn now(&self) -> u64 {
        (self.hooks.now_ms)()
    }

    fn with_core(&self, f: impl FnOnce(&mut CredCore, u64)) {
        let fx = {
            let mut c = self.core.lock().unwrap();
            let now = self.now();
            f(&mut c, now);
            c.take_effects()
        };
        for e in fx {
            self.perform(e);
        }
    }

    pub fn tick(&self) {
        // a running entry activity that never reported back (the user left it open) holds the next launch for ENTRY_ACTIVITY_HOLD only
        let due: Vec<String> = {
            let w = self.waiting.lock().unwrap();
            let run = self.launched.lock().unwrap();
            let mut v: Vec<String> = w
                .iter()
                .filter_map(|(_, e, _)| match &e.source {
                    Source::Android { package, .. } if run.get(package).map_or(true, |(_, since)| since.elapsed() >= ENTRY_ACTIVITY_HOLD) => Some(package.clone()),
                    _ => None,
                })
                .collect();
            v.dedup();
            v
        };
        for p in due {
            self.launched.lock().unwrap().remove(&p);
            self.launch_next(&p);
        }
        if self.core.lock().unwrap().has_pending() {
            self.with_core(|c, now| c.tick(now));
        }
    }

    // ---- providers ----------------------------------------------------------------------------------

    /// The enabled Android providers (`Settings.Secure.credential_service`): the ones the user turned on and that are still valid.
    pub fn enabled_providers(&self) -> Vec<(String, String)> {
        let list = self.hooks.store.get(STORE_KEY_ENABLED).unwrap_or_default();
        let valid: Vec<(String, String)> = self.hooks.pkg.credential_services().into_iter().map(|e| (e.package, e.class)).collect();
        list.split(',').filter(|s| !s.is_empty()).filter_map(|s| s.split_once('/')).map(|(p, c)| (p.to_string(), if let Some(r) = c.strip_prefix('.') { format!("{p}.{r}") } else { c.to_string() })).filter(|x| valid.contains(x)).collect()
    }

    pub fn set_enabled(&self, providers: &[String], primary: &[String]) {
        self.hooks.store.set(STORE_KEY_ENABLED, Some(&providers.join(",")));
        self.hooks.store.set(STORE_KEY_PRIMARY, Some(&primary.join(",")));
        self.note(format!("enabled providers: {providers:?}"));
    }

    /// The system providers (`android.service.credentials.system.CredentialProviderService`, system apps only): always asked, like the platform
    /// does, but only for a request with a custom option type (`TYPE_GOOGLE_ID_TOKEN_CREDENTIAL` and the like): their capability metadata is not
    /// read, and they have nothing for passwords or passkeys here.
    pub fn system_providers(&self) -> Vec<(String, String)> {
        self.hooks.pkg.credential_system_services().into_iter().map(|e| (e.package, e.class)).collect()
    }

    fn sources(&self, password_ok: bool, system_ok: bool) -> Vec<Source> {
        let mut v: Vec<Source> = self.enabled_providers().into_iter().map(|(package, class)| Source::Android { package, class }).collect();
        if system_ok {
            for (package, class) in self.system_providers() {
                let s = Source::Android { package, class };
                if !v.contains(&s) {
                    v.push(s);
                }
            }
        }
        if password_ok && self.hooks.rubisco.is_some() && self.hooks.store.get("credential_rubisco").as_deref() != Some("0") {
            v.push(Source::Rubisco);
        }
        v
    }

    // ---- requests -----------------------------------------------------------------------------------

    pub fn execute_get(&self, req: GetReqWire, callback: SpIBinder, package: &str) -> ReqId {
        let password = req.options.iter().any(|o| o.type_ == TYPE_PASSWORD);
        let custom = req.options.iter().any(|o| o.type_ != TYPE_PASSWORD && o.type_ != TYPE_PUBLIC_KEY);
        let sources = self.sources(password, custom);
        // what asked, for the log of "why did it fail instantly": the option types and who will be asked
        self.note(format!(
            "getCredential from {package}: options {:?}, asking {:?}",
            req.options.iter().map(|o| o.type_.rsplit('.').next().unwrap_or("").to_string()).collect::<Vec<_>>(),
            sources.iter().map(Source::key).collect::<Vec<_>>()
        ));
        let origin = req.origin.clone();
        let id = {
            let mut id = 0;
            // the request must be registered before the effects run (they need its context)
            let mut c = self.core.lock().unwrap();
            let now = self.now();
            id = {
                let r = c.begin(ReqKind::Get, package, sources, now);
                let _ = id;
                r
            };
            self.reqs.lock().unwrap().insert(id, ReqCtx { ctx: Ctx::Get(req), callback, package: package.to_string(), origin, answer: None });
            let fx = c.take_effects();
            drop(c);
            for e in fx {
                self.perform(e);
            }
            id
        };
        self.note(format!("getCredential {id} from {package}"));
        id
    }

    pub fn execute_create(&self, req: CreateReqWire, callback: SpIBinder, package: &str) -> ReqId {
        let password = req.type_ == TYPE_PASSWORD;
        let sources = self.sources(password, false);
        let origin = req.origin.clone();
        let mut c = self.core.lock().unwrap();
        let now = self.now();
        let id = c.begin(ReqKind::Create, package, sources, now);
        self.reqs.lock().unwrap().insert(id, ReqCtx { ctx: Ctx::Create(req), callback, package: package.to_string(), origin, answer: None });
        let fx = c.take_effects();
        drop(c);
        for e in fx {
            self.perform(e);
        }
        self.note(format!("createCredential {id} from {package}"));
        id
    }

    pub fn cancel(&self, req: ReqId) {
        self.note(format!("request {req} cancelled by the app (or its callback died)"));
        self.with_core(|c, _| c.cancelled(req));
    }

    /// The selector's answer.
    pub fn selected(&self, req: ReqId, index: usize) {
        self.with_core(|c, now| c.select(req, index, now));
    }

    pub fn dismissed(&self, req: ReqId) {
        self.with_core(|c, _| c.dismissed(req));
    }

    /// An activity finished: if it is a provider's entry we launched, the request goes on.
    pub fn activity_finished(&self, launch_extras: &[u8], result_code: i32, result_extras: &[u8]) {
        let parsed = Bundle::from_wire(launch_extras.to_vec());
        if let Err(e) = &parsed {
            self.note(format!("an activity finished with extras this service cannot read ({} B): {e:?}", launch_extras.len()));
        }
        let Some(id) = parsed.ok().and_then(|b| match b.get(EXTRA_REQUEST_ID) {
            Some(BValue::Long(v)) => Some(*v as u64),
            _ => None,
        }) else {
            return;
        };
        let data = if result_extras.is_empty() { None } else { Bundle::from_wire(result_extras.to_vec()).ok() };
        self.note(format!("entry activity of request {id} finished: result {result_code}"));
        // the provider's activity is over: whoever waited for it starts (after this result is handled below)
        let freed: Vec<String> = {
            let mut run = self.launched.lock().unwrap();
            let keys: Vec<String> = run.iter().filter(|(_, (r, _))| *r == id).map(|(k, _)| k.clone()).collect();
            for k in &keys {
                run.remove(k);
            }
            keys
        };
        struct Next<'a>(&'a CredentialSvc, Vec<String>);
        impl Drop for Next<'_> {
            fn drop(&mut self) {
                for p in &self.1 {
                    self.0.launch_next(p);
                }
            }
        }
        let _next = Next(self, freed);
        let found = {
            let mut rq = self.reqs.lock().unwrap();
            let Some(r) = rq.get_mut(&id) else { return };
            let key = match &r.ctx {
                Ctx::Get(_) => EXTRA_GET_CREDENTIAL_RESPONSE,
                Ctx::Create(_) => EXTRA_CREATE_CREDENTIAL_RESPONSE,
            };
            let payload = data.as_ref().and_then(|b| match b.get(key) {
                Some(BValue::Parcelable(pv)) => match &pv.payload {
                    rbabi_intent::Payload::Bytes(b) => Some(b.clone()),
                    _ => None,
                },
                _ => None,
            });
            if result_code == RESULT_OK {
                if let Some(bytes) = payload {
                    let mut p = Parcel::new();
                    p.write_i32(1);
                    p.write_bytes_padded(&bytes);
                    p.rewind();
                    r.answer = Some(p);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        // the provider can say why (androidx `PendingIntentHandler.setGetCredentialException`): the type string is in the serialized exception
        let said_canceled = data.as_ref().is_some_and(|b| match b.get(EXTRA_GET_CREDENTIAL_EXCEPTION) {
            Some(BValue::Serializable { data, .. }) => data.windows(b"TYPE_USER_CANCELED".len()).any(|w| w == b"TYPE_USER_CANCELED"),
            _ => false,
        });
        if found {
            self.with_core(|c, _| c.answered(id));
        } else {
            self.with_core(|c, _| c.launch_failed(id, result_code != RESULT_OK || said_canceled, "the credential provider returned no credential"));
        }
    }

    // ---- effects ------------------------------------------------------------------------------------

    fn perform(&self, e: CredEffect) {
        match e {
            CredEffect::Query { req, source, kind } => self.query(req, source, kind),
            CredEffect::Show { req, package, kind, entries } => {
                self.note(format!("selector for {req}: {:?}", entries.iter().map(|e| e.title.clone()).collect::<Vec<_>>()));
                self.hooks.shell.show(req, &package, kind, &entries);
            }
            CredEffect::Hide { req } => self.hooks.shell.hide(req),
            CredEffect::Launch { req, entry } => self.launch(req, entry),
            CredEffect::RubiscoFill { req, provider, handle } => {
                let (Some(r), weak) = (self.hooks.rubisco.clone(), self.weak.clone()) else { return };
                std::thread::spawn(move || {
                    let res = r.fill(&provider, &handle);
                    if let Some(s) = weak.upgrade() {
                        s.rubisco_filled(req, res);
                    }
                });
            }
            CredEffect::Succeed { req } => {
                let ctx = self.reqs.lock().unwrap().get_mut(&req).map(|r| (r.callback.clone(), r.answer.take(), matches!(r.ctx, Ctx::Get(_))));
                if let Some((cb, Some(answer), is_get)) = ctx {
                    // IGetCredentialCallback.onResponse / ICreateCredentialCallback.onResponse (code 2)
                    let mut p = Parcel::new();
                    p.write_interface_token(if is_get { "android.credentials.IGetCredentialCallback" } else { "android.credentials.ICreateCredentialCallback" });
                    let _ = p.append_from(&answer, 0, answer.data_size());
                    self.note(format!("request {req} answered"));
                    let _ = cb.transact(F + 1, &p, FLAG_ONEWAY);
                }
            }
            CredEffect::Fail { req, error_type, message } => {
                let ctx = self.reqs.lock().unwrap().get(&req).map(|r| (r.callback.clone(), matches!(r.ctx, Ctx::Get(_))));
                if let Some((cb, is_get)) = ctx {
                    self.note(format!("request {req} failed: {error_type}"));
                    let mut p = Parcel::new();
                    p.write_interface_token(if is_get { "android.credentials.IGetCredentialCallback" } else { "android.credentials.ICreateCredentialCallback" });
                    p.write_string16(Some(&error_type));
                    p.write_string16(Some(&message));
                    let _ = cb.transact(F + 2, &p, FLAG_ONEWAY);
                }
            }
            CredEffect::Done { req } => {
                self.reqs.lock().unwrap().remove(&req);
                self.last.lock().unwrap().remove(&req);
            }
        }
    }

    fn certs(&self, package: &str) -> Vec<Vec<u8>> {
        (self.hooks.signing)(package)
    }

    fn query(&self, req: ReqId, source: Source, kind: ReqKind) {
        match source.clone() {
            Source::Rubisco => {
                let (Some(r), weak) = (self.hooks.rubisco.clone(), self.weak.clone()) else { return };
                let (package, origin) = {
                    let rq = self.reqs.lock().unwrap();
                    let Some(c) = rq.get(&req) else { return };
                    (c.package.clone(), c.origin.clone())
                };
                std::thread::spawn(move || {
                    let q = CredQuery {
                        package,
                        web_domain: origin.as_deref().map(|o| o.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string()),
                        fields: vec![ClassifiedField { id: rbautofill::AutofillId::view(0), kind: FieldKind::Password, focused: true, node_hint: None }],
                        ..Default::default()
                    };
                    let entries: Vec<Entry> = match kind {
                        ReqKind::Get => r
                            .query(&q)
                            .into_iter()
                            .map(|c| Entry {
                                view: EntryView { provider: "Rubisco".into(), title: c.username.clone().unwrap_or_else(|| c.label.clone()), subtitle: c.label.clone(), kind: EntryKind::Credential },
                                source: Source::Rubisco,
                                intent: None,
                                rubisco: Some((c.provider, c.handle)),
                                option_id: None,
                            })
                            .collect(),
                        // "save to Rubisco": one create entry
                        ReqKind::Create => vec![Entry {
                            view: EntryView { provider: "Rubisco".into(), title: "Save password".into(), subtitle: "Rubisco password manager".into(), kind: EntryKind::Create },
                            source: Source::Rubisco,
                            intent: None,
                            rubisco: Some(("save".into(), String::new())),
                            option_id: None,
                        }],
                    };
                    if let Some(s) = weak.upgrade() {
                        s.provider_done(req, Source::Rubisco, entries);
                    }
                });
            }
            Source::Android { package, class } => {
                let weak = self.weak.clone();
                let (pk, cl) = (package.clone(), class.clone());
                self.with_service(&package, &class, Box::new(move |b| {
                    let Some(svc) = weak.upgrade() else { return };
                    let Some(b) = b else { return svc.provider_done(req, Source::Android { package: pk, class: cl }, vec![]) };
                    svc.ask_provider(req, &b, Source::Android { package: pk, class: cl }, kind);
                }));
            }
        }
    }

    fn ask_provider(&self, req: ReqId, b: &SpIBinder, source: Source, kind: ReqKind) {
        let (package, origin, request) = {
            let rq = self.reqs.lock().unwrap();
            let Some(c) = rq.get(&req) else { return };
            let mut p = Parcel::new();
            match &c.ctx {
                Ctx::Get(g) => {
                    let opts: Vec<(String, Bundle, String)> = g.options.iter().enumerate().map(|(i, o)| (o.type_.clone(), o.query.clone(), format!("{}", i))).collect();
                    write_begin_get_request(&mut p, &c.package, &self.certs(&c.package), c.origin.as_deref(), &opts);
                }
                Ctx::Create(cr) => write_begin_create_request(&mut p, &c.package, &self.certs(&c.package), c.origin.as_deref(), &cr.type_, &cr.query),
            }
            (c.package.clone(), c.origin.clone(), p)
        };
        let _ = (package, origin);
        let weak = self.weak.clone();
        let src = source.clone();
        let cb = SpIBinder::new_local(ProviderCallback {
            descriptor: if kind == ReqKind::Get { GET_CALLBACK } else { CREATE_CALLBACK },
            create: kind == ReqKind::Create,
            on_answer: Arc::new(move |a| {
                let Some(svc) = weak.upgrade() else { return };
                let entries = match a {
                    ProviderAnswer::Get(mut p) => match read_begin_get_response(&mut p) {
                        Ok(r) => svc.entries_of_get(&src, r),
                        Err(e) => {
                            // the answer holds titles and intents only (no secret: those arrive after the user's pick): keep its head to find what the reader does not know
                            let hex: String = p.data().iter().take(3000).map(|b| format!("{b:02x}")).collect();
                            svc.note(format!("{}: response unreadable (status {e}, gave up at {}, read {} of {} bytes) {hex}", src.key(), crate::remoteviews::why(), p.data_position(), p.data_size()));
                            vec![]
                        }
                    },
                    ProviderAnswer::Create(mut p) => match read_begin_create_response(&mut p) {
                        Ok(r) => svc.entries_of_create(&src, r),
                        Err(e) => {
                            svc.note(format!("{}: response unreadable (status {e})", src.key()));
                            vec![]
                        }
                    },
                    ProviderAnswer::Failure(m) => {
                        svc.note(format!("{}: failure {m}", src.key()));
                        vec![]
                    }
                };
                svc.provider_done(req, src.clone(), entries);
            }),
        });
        let mut p = Parcel::new();
        p.write_interface_token(PROVIDER_DESCRIPTOR);
        let _ = p.append_from(&request, 0, request.data_size());
        p.write_strong_binder(Some(&cb));
        let code = if kind == ReqKind::Get { F } else { F + 1 };
        self.note(format!("{} <- {}", source.key(), if kind == ReqKind::Get { "onBeginGetCredential" } else { "onBeginCreateCredential" }));
        if b.transact(code, &p, FLAG_ONEWAY).is_err() {
            self.provider_done(req, source, vec![]);
        }
    }

    fn entry_from(&self, src: &Source, e: &SliceEntry, kind: EntryKind, option_id: Option<String>) -> Entry {
        let label = match src {
            Source::Android { package, .. } => self.hooks.pkg.app_label(package).unwrap_or_else(|| package.clone()),
            Source::Rubisco => "Rubisco".into(),
        };
        Entry {
            view: EntryView { provider: label, title: e.title.clone(), subtitle: e.subtitle.clone(), kind },
            source: src.clone(),
            intent: e.intent.clone().map(|b| self.handles.put_binder_for(0, b)),
            rubisco: None,
            option_id,
        }
    }

    fn entries_of_get(&self, src: &Source, r: BeginGetResponse) -> Vec<Entry> {
        let mut v: Vec<Entry> = r.credentials.iter().map(|(_, id, e)| self.entry_from(src, e, EntryKind::Credential, id.clone())).collect();
        v.extend(r.authentication.iter().map(|e| self.entry_from(src, e, EntryKind::Authentication, None)));
        v.extend(r.actions.iter().map(|e| self.entry_from(src, e, EntryKind::Action, None)));
        v.extend(r.remote.iter().map(|e| self.entry_from(src, e, EntryKind::Remote, None)));
        v
    }

    fn entries_of_create(&self, src: &Source, r: BeginCreateResponse) -> Vec<Entry> {
        let mut v: Vec<Entry> = r.entries.iter().map(|e| self.entry_from(src, e, EntryKind::Create, None)).collect();
        v.extend(r.remote.iter().map(|e| self.entry_from(src, e, EntryKind::Remote, None)));
        v
    }

    fn provider_done(&self, req: ReqId, src: Source, entries: Vec<Entry>) {
        self.note(format!("{} answered request {req}: {} entr(y/ies)", src.key(), entries.len()));
        // remember what the selector will show, in order, for the user's pick
        {
            let mut l = self.last.lock().unwrap();
            l.entry(req).or_default().extend(entries.iter().cloned());
        }
        self.with_core(|c, now| c.provider_done(req, &src, entries, now));
    }

    fn launch(&self, req: ReqId, entry: Entry) {
        if let Source::Android { package, .. } = &entry.source {
            let mut run = self.launched.lock().unwrap();
            if let Some((other, since)) = run.get(package) {
                if *other != req && since.elapsed() < ENTRY_ACTIVITY_HOLD {
                    let other = *other;
                    drop(run);
                    self.note(format!("request {req}: the entry activity of {package} is still running for request {other}: waiting for it"));
                    self.waiting.lock().unwrap().push((req, entry, Instant::now()));
                    return;
                }
            }
            run.insert(package.clone(), (req, Instant::now()));
        }
        self.do_launch(req, entry)
    }

    /// An entry activity of `package` is over (finished, or its hold ran out): the next waiting launch of that provider starts.
    fn launch_next(&self, package: &str) {
        let next = {
            let mut w = self.waiting.lock().unwrap();
            let rq = self.reqs.lock().unwrap();
            // requests that are gone (cancelled, answered) are dropped
            w.retain(|(r, _, _)| rq.contains_key(r));
            match w.iter().position(|(_, e, _)| matches!(&e.source, Source::Android { package: p, .. } if p == package)) {
                Some(i) => Some(w.remove(i)),
                None => None,
            }
        };
        if let Some((req, entry, _)) = next {
            self.launch(req, entry);
        }
    }

    fn do_launch(&self, req: ReqId, entry: Entry) {
        let (sender, fill) = {
            let rq = self.reqs.lock().unwrap();
            let Some(c) = rq.get(&req) else { return };
            let Some(sender) = entry.intent.and_then(|h| self.handles.binder(h)) else { drop(rq); return self.with_core(|c, _| c.launch_failed(req, false, "no pending intent")) };
            let certs = self.certs(&c.package);
            let mut extras = Bundle::new();
            extras.put(EXTRA_REQUEST_ID, BValue::Long(req as i64));
            match &c.ctx {
                Ctx::Get(g) => {
                    let id: Option<usize> = entry.option_id.as_deref().and_then(|s| s.parse().ok());
                    let opts: Vec<&OptionWire> = match id.and_then(|i| g.options.get(i)) {
                        Some(o) => vec![o],
                        None => g.options.iter().collect(),
                    };
                    extras.put_parcelable_value(EXTRA_GET_CREDENTIAL_REQUEST, service_get_request(&c.package, &certs, c.origin.as_deref(), &opts));
                }
                Ctx::Create(cr) => {
                    extras.put_parcelable_value(EXTRA_CREATE_CREDENTIAL_REQUEST, service_create_request(&c.package, &certs, c.origin.as_deref(), &cr.type_, &cr.data));
                }
            }
            let mut i = Intent::default();
            i.extras = Some(extras);
            (sender, i)
        };
        self.note(format!("launching the entry activity of request {req}"));
        if !self.hooks.launcher.launch(&sender, &fill) {
            self.with_core(|c, _| c.launch_failed(req, false, "the entry could not be started"));
        }
    }

    /// The Rubisco provider finished a `fill` (or a `save`).
    fn rubisco_filled(&self, req: ReqId, res: Result<Secrets, ProviderError>) {
        let kind = self.reqs.lock().unwrap().get(&req).map(|r| matches!(r.ctx, Ctx::Get(_)));
        let Some(is_get) = kind else { return };
        match (res, is_get) {
            (Ok(s), true) => {
                let mut data = Bundle::new();
                data.put_string(BUNDLE_KEY_ID, s.username.as_ref().map(|u| u.expose().to_string()).unwrap_or_default());
                data.put_string(BUNDLE_KEY_PASSWORD, s.password.as_ref().map(|p| p.expose().to_string()).unwrap_or_default());
                // GetCredentialResponse: typed Credential(type, data)
                let mut p = Parcel::new();
                p.write_i32(1);
                p.write_i32(1);
                p.write_string8(Some(TYPE_PASSWORD));
                data.write_to_parcel(&mut p);
                p.rewind();
                if let Some(r) = self.reqs.lock().unwrap().get_mut(&req) {
                    r.answer = Some(p);
                }
                self.with_core(|c, _| c.answered(req));
            }
            (Ok(_), false) => self.with_core(|c, _| c.launch_failed(req, false, "unexpected")),
            (Err(e), _) => self.with_core(|c, _| c.launch_failed(req, e == ProviderError::Cancelled, "the Rubisco provider refused")),
        }
    }

    /// A `createCredential` of a password for the Rubisco providers (the selected "save" entry): the data bundle holds id and password.
    pub fn rubisco_save(&self, req: ReqId) {
        let (is_create, data, package) = {
            let rq = self.reqs.lock().unwrap();
            let Some(c) = rq.get(&req) else { return };
            match &c.ctx {
                Ctx::Create(cr) => (true, Some(cr.data.clone()), c.package.clone()),
                _ => (false, None, c.package.clone()),
            }
        };
        if let (true, Some(d), Some(r)) = (is_create, data, self.hooks.rubisco.clone()) {
            let id = match d.get(BUNDLE_KEY_ID) {
                Some(BValue::String(s)) => Some(s.clone()),
                _ => None,
            };
            let pw = match d.get(BUNDLE_KEY_PASSWORD) {
                Some(BValue::String(s)) => Some(s.clone()),
                _ => None,
            };
            let cand = SaveCandidate { label: package.clone(), username: id.map(rbautofill::Secret::new), password: pw.map(rbautofill::Secret::new), package, web_domain: None };
            let res = r.save(&cand);
            let ok = res.is_ok();
            if ok {
                let mut p = Parcel::new();
                p.write_i32(1);
                Bundle::new().write_to_parcel(&mut p);
                p.rewind();
                if let Some(r) = self.reqs.lock().unwrap().get_mut(&req) {
                    r.answer = Some(p);
                }
                self.with_core(|c, _| c.answered(req));
            } else {
                self.with_core(|c, _| c.launch_failed(req, false, "the Rubisco provider could not save"));
            }
        }
    }

    fn with_service(&self, package: &str, class: &str, job: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        let key = (package.to_string(), class.to_string());
        if let Some(b) = self.conns.lock().unwrap().get(&key).cloned() {
            if b.ping() {
                return job(Some(b));
            }
            self.conns.lock().unwrap().remove(&key);
        }
        let weak = self.weak.clone();
        self.hooks.binder.bind(
            0,
            package,
            class,
            PROVIDER_ACTION,
            Box::new(move |b| {
                if let (Some(svc), Some(b)) = (weak.upgrade(), &b) {
                    svc.conns.lock().unwrap().insert(key, b.clone());
                }
                job(b);
            }),
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the binder
// ---------------------------------------------------------------------------------------------------------------

pub struct CredentialBinder {
    pub svc: Arc<CredentialSvc>,
}

struct Death(Weak<CredentialSvc>, ReqId);
impl DeathRecipient for Death {
    fn binder_died(&self, _w: &SpIBinder) {
        if let Some(s) = self.0.upgrade() {
            s.cancel(self.1);
        }
    }
}

fn cancel_signal(svc: &Arc<CredentialSvc>, req: ReqId) -> SpIBinder {
    let w = Arc::downgrade(svc);
    SpIBinder::new_local(CancelSignal {
        on_cancel: Arc::new(move || {
            if let Some(s) = w.upgrade() {
                s.cancel(req);
            }
        }),
    })
}

impl CredentialBinder {
    fn typed_get(p: &mut Parcel) -> PResult<GetReqWire> {
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        read_get_request(p)
    }

    fn check_package(&self, package: &str) -> bool {
        let uid = calling_uid() as i32;
        uid == 0 || uid == 1000 || uid == 2000 || self.svc.hooks.pkg.package_uid(package) == Some(uid)
    }

    fn handle(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> PResult<()> {
        let svc = &self.svc;
        match code {
            code::EXECUTE_GET_CREDENTIAL => {
                let req = Self::typed_get(d)?;
                let callback = d.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                let package = d.read_string16()?.unwrap_or_default();
                if !self.check_package(&package) {
                    reply.write_exception_security(&format!("{package} does not belong to uid {}", calling_uid()));
                    return Ok(());
                }
                let id = svc.execute_get(req, callback.clone(), &package);
                let _ = callback.link_to_death(Arc::new(Death(Arc::downgrade(svc), id)));
                reply.write_no_exception();
                reply.write_strong_binder(Some(&cancel_signal(svc, id)));
            }
            code::EXECUTE_CREATE_CREDENTIAL => {
                if d.read_i32()? == 0 {
                    return Err(UNEXPECTED_NULL);
                }
                let req = read_create_request(d)?;
                let callback = d.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                let package = d.read_string16()?.unwrap_or_default();
                if !self.check_package(&package) {
                    reply.write_exception_security(&format!("{package} does not belong to uid {}", calling_uid()));
                    return Ok(());
                }
                let id = svc.execute_create(req, callback.clone(), &package);
                let _ = callback.link_to_death(Arc::new(Death(Arc::downgrade(svc), id)));
                reply.write_no_exception();
                reply.write_strong_binder(Some(&cancel_signal(svc, id)));
            }
            code::EXECUTE_PREPARE_GET_CREDENTIAL | code::GET_CANDIDATE_CREDENTIALS => {
                // (request, prepare callback, get callback, package) / (request, callback, clientCallback, package): not offered
                let _ = Self::typed_get(d)?;
                let cb = d.read_strong_binder()?;
                if let Some(cb) = cb {
                    let mut p = Parcel::new();
                    p.write_interface_token(if code == code::EXECUTE_PREPARE_GET_CREDENTIAL { "android.credentials.IPrepareGetCredentialCallback" } else { "android.credentials.IGetCandidateCredentialsCallback" });
                    p.write_string16(Some(ERR_GET_UNKNOWN));
                    p.write_string16(Some("this credential service does not support the prepare / candidate API"));
                    let _ = cb.transact(F + 1, &p, FLAG_ONEWAY);
                }
                reply.write_no_exception();
                reply.write_strong_binder(None);
            }
            code::CLEAR_CREDENTIAL_STATE => {
                // ClearCredentialStateRequest: only a state to forget; answered as done
                let mut cb = None;
                if d.read_i32()? != 0 {
                    // ClearCredentialStateRequest(Bundle data) is a Bundle then the callback
                    let _ = read_bundle(d)?;
                    cb = d.read_strong_binder()?;
                }
                if let Some(cb) = cb {
                    let mut p = Parcel::new();
                    p.write_interface_token("android.credentials.IClearCredentialStateCallback");
                    let _ = cb.transact(F, &p, FLAG_ONEWAY);
                }
                reply.write_no_exception();
                reply.write_strong_binder(None);
            }
            code::SET_ENABLED_PROVIDERS => {
                let uid = calling_uid();
                let n = d.read_i32()?;
                let mut primary = Vec::new();
                for _ in 0..n.max(0) {
                    primary.extend(d.read_string16()?);
                }
                let n = d.read_i32()?;
                let mut all = Vec::new();
                for _ in 0..n.max(0) {
                    all.extend(d.read_string16()?);
                }
                let _user = d.read_i32()?;
                let cb = d.read_strong_binder()?;
                let mut p = Parcel::new();
                if uid == 0 || uid == 1000 || uid == 2000 {
                    svc.set_enabled(&all, &primary);
                    p.write_interface_token("android.credentials.ISetEnabledProvidersCallback");
                    if let Some(cb) = cb {
                        let _ = cb.transact(F, &p, FLAG_ONEWAY);
                    }
                } else if let Some(cb) = cb {
                    p.write_interface_token("android.credentials.ISetEnabledProvidersCallback");
                    p.write_string16(Some("android.credentials.SetEnabledProvidersException.TYPE_PERMISSION_DENIED"));
                    p.write_string16(Some("only the system and the shell choose credential providers"));
                    let _ = cb.transact(F + 1, &p, FLAG_ONEWAY);
                }
                reply.write_no_exception();
            }
            code::REGISTER_CREDENTIAL_DESCRIPTION | code::UNREGISTER_CREDENTIAL_DESCRIPTION => {
                reply.write_no_exception();
            }
            code::IS_ENABLED_CREDENTIAL_PROVIDER_SERVICE => {
                let comp = if d.read_i32()? != 0 { Some(ComponentName::read_from_parcel(d)?) } else { None };
                let enabled = comp.is_some_and(|c| svc.enabled_providers().contains(&(c.package_name().to_string(), c.class_name().to_string())));
                reply.write_no_exception();
                reply.write_bool(enabled);
            }
            code::GET_CREDENTIAL_PROVIDER_SERVICES | code::GET_CREDENTIAL_PROVIDER_SERVICES_FOR_TESTING => {
                reply.write_no_exception();
                reply.write_i32(0); // List<CredentialProviderInfo>: empty (documented limit)
            }
            code::IS_SERVICE_ENABLED => {
                reply.write_no_exception();
                reply.write_bool(true);
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

trait WriteSecurity {
    fn write_exception_security(&mut self, msg: &str);
}
impl WriteSecurity for Parcel {
    fn write_exception_security(&mut self, msg: &str) {
        rbbinder::Status::security(msg.to_string()).write_header(self);
    }
}

impl Remotable for CredentialBinder {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        match self.handle(code, data, reply) {
            Ok(()) => OK,
            Err(UNKNOWN_TRANSACTION) => UNKNOWN_TRANSACTION,
            Err(e) => {
                rbbinder::Status::illegal_argument(format!("credential request unreadable (status {e})")).write_header(reply);
                OK
            }
        }
    }
}

/// The text of a `Slice` entry written the way the test provider and androidx do (title, subtitle, action).
pub fn write_entry_slice(p: &mut Parcel, title: &str, subtitle: &str, action: &SpIBinder) {
    p.write_string_array(Some(&[]));
    p.write_i32(3);
    for (hint, text) in [("title", title), ("subtitle", subtitle)] {
        p.write_i32(1);
        p.write_string_array(Some(&[Some(hint.to_string())]));
        p.write_string16(Some("text"));
        p.write_string16(None);
        write_text(p, Some(text));
    }
    // the action: PendingIntent binder, then its slice (empty)
    p.write_i32(1);
    p.write_string_array(Some(&[]));
    p.write_string16(Some("action"));
    p.write_string16(None);
    p.write_strong_binder(Some(action));
    p.write_string_array(Some(&[]));
    p.write_i32(0); // its items
    p.write_i32(1); // its Uri (StringUri, empty)
    p.write_string8(Some(""));
    p.write_i32(0); // its spec: none
    // the outer slice: Uri, then its SliceSpec
    p.write_i32(1);
    p.write_string8(Some(""));
    p.write_i32(1);
    p.write_string16(Some("test"));
    p.write_i32(1);
}

#[allow(dead_code)]
fn _unused(_: Instant, _: Option<Handle>, _: fn(&mut Parcel) -> PResult<Option<String>>) {
    let _ = read_text;
}
