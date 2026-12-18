//! The credential service against fakes: an app's `CredentialManager` call, a fake `CredentialProviderService` that answers with a real
//! `BeginGetCredentialResponse` parcel (a `Slice` with an action), the selector, the entry activity (simulated by the result observer's
//! call), and a Rubisco provider.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbabi_intent::{Bundle, Intent, ParcelableValue, Value as BValue};
use rbautofill::credman::*;
use rbautofill::provider::*;
use rbautofill::CredQuery;
use rbbinder::binder::FnService;
use rbbinder::{Parcel, Parcelable, SpIBinder, FIRST_CALL_TRANSACTION as F, FLAG_ONEWAY};
use rbsvc_autofill::credential::*;
use rbsvc_autofill::traits::*;

const APP: &str = "org.example.app";
const PROV: &str = "org.example.provider";
const CLS: &str = "org.example.provider.Cred";

fn uid() -> i32 {
    unsafe { libc::getuid() as i32 }
}

struct Pkg {
    system: bool,
}
impl PackageEnv for Pkg {
    fn package_uid(&self, p: &str) -> Option<i32> {
        (p == APP || p == PROV).then(uid)
    }
    fn service_check(&self, _: &str, _: &str) -> ServiceCheck {
        ServiceCheck { exists: true, enabled: true, permission: None }
    }
    fn app_label(&self, p: &str) -> Option<String> {
        Some(format!("label of {p}"))
    }
    fn autofill_services(&self) -> Vec<ServiceEntry> {
        vec![]
    }
    fn credential_services(&self) -> Vec<ServiceEntry> {
        vec![ServiceEntry { package: PROV.into(), class: CLS.into(), label: "Provider".into(), settings_activity: None }]
    }
    fn credential_system_services(&self) -> Vec<ServiceEntry> {
        if self.system {
            vec![ServiceEntry { package: PROV.into(), class: CLS.into(), label: "Provider".into(), settings_activity: None }]
        } else {
            vec![]
        }
    }
}

#[derive(Default)]
struct Selector {
    shown: Mutex<Vec<(u64, String, Vec<EntryView>)>>,
    hidden: Mutex<Vec<u64>>,
}
impl ShellCredentials for Selector {
    fn show(&self, req: u64, package: &str, _k: ReqKind, entries: &[EntryView]) {
        self.shown.lock().unwrap().push((req, package.to_string(), entries.to_vec()));
    }
    fn hide(&self, req: u64) {
        self.hidden.lock().unwrap().push(req);
    }
}

#[derive(Default)]
struct Launcher {
    launched: Mutex<Vec<Intent>>,
}
impl EntryLauncher for Launcher {
    fn launch(&self, _sender: &SpIBinder, fill_in: &Intent) -> bool {
        self.launched.lock().unwrap().push(fill_in.clone());
        true
    }
}

struct Binder(SpIBinder);
impl ServiceBinder for Binder {
    fn bind(&self, _u: i32, p: &str, c: &str, a: &str, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        assert_eq!((p, c, a), (PROV, CLS, "android.service.credentials.CredentialProviderService"));
        done(Some(self.0.clone()));
    }
    fn unbind(&self, _u: i32, _p: &str, _c: &str) {}
}

struct FakeRubisco;
impl CredentialProviders for FakeRubisco {
    fn providers(&self) -> Vec<ProviderInfo> {
        vec![]
    }
    fn query(&self, q: &CredQuery) -> Vec<Candidate> {
        assert_eq!(q.package, APP);
        vec![Candidate { provider: "secretservice".into(), handle: "/org/freedesktop/secrets/collection/login/1".into(), label: "Example".into(), username: Some("erin".into()), has_password: true, has_otp: false, origin: None }]
    }
    fn fill(&self, p: &str, h: &str) -> Result<Secrets, ProviderError> {
        assert_eq!((p, h), ("secretservice", "/org/freedesktop/secrets/collection/login/1"));
        Ok(Secrets { username: Some(rbautofill::Secret::new("erin")), password: Some(rbautofill::Secret::new("erin-pw")), otp: None })
    }
    fn save(&self, c: &SaveCandidate) -> Result<(), ProviderError> {
        assert_eq!(c.password.as_ref().map(|p| p.expose()), Some("hunter2"));
        Ok(())
    }
}

/// The provider app: answers `onBeginGetCredential` / `onBeginCreateCredential` with one entry whose `PendingIntent` is a binder.
fn fake_provider(seen: Arc<Mutex<Vec<String>>>, action: SpIBinder) -> SpIBinder {
    SpIBinder::new_local(FnService {
        descriptor: PROVIDER_DESCRIPTOR.into(),
        f: move |c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            assert!(d.enforce_interface(PROVIDER_DESCRIPTOR));
            let get = c == F;
            // typed request, then (as `BeginGetCredentialRequest(Parcel)` does) the typed CallingAppInfo (package, typed SigningInfo,
            // origin), then the typed list of options
            assert_eq!(d.read_i32().unwrap(), 1);
            assert_eq!(d.read_i32().unwrap(), 1);
            let pkg = d.read_string8().unwrap().unwrap();
            let signing = d.read_i32().unwrap();
            if signing != 0 {
                rbabi_pm::SigningInfo::read_from_parcel(d).unwrap();
            }
            let _origin = d.read_string8().unwrap();
            let mut ty = String::new();
            if get {
                let n = d.read_i32().unwrap();
                for _ in 0..n {
                    assert_eq!(d.read_i32().unwrap(), 1);
                    ty = d.read_string8().unwrap().unwrap();
                    Bundle::read_nullable(d).unwrap();
                    let id = d.read_string8().unwrap().unwrap();
                    seen.lock().unwrap().push(format!("get {pkg} {ty} id={id} signing={}", signing != 0));
                }
            } else {
                ty = d.read_string8().unwrap().unwrap();
                Bundle::read_nullable(d).unwrap();
                seen.lock().unwrap().push(format!("create {pkg} {ty}"));
            }
            let cb = d.read_strong_binder().unwrap().unwrap();
            let mut p = Parcel::new();
            p.write_interface_token(if get { "android.service.credentials.IBeginGetCredentialCallback" } else { "android.service.credentials.IBeginCreateCredentialCallback" });
            p.write_i32(1); // onSuccess(in Response): typed
            if get {
                // credentialEntries: ParceledListSlice<CredentialEntry>
                p.write_string16(Some("android.content.pm.ParceledListSlice"));
                p.write_i32(1);
                p.write_string16(Some("android.service.credentials.CredentialEntry"));
                p.write_i32(1);
                p.write_string8(Some(&ty));
                p.write_i32(1);
                write_entry_slice(&mut p, "alice@example.org", "Test vault", &action);
                p.write_string8(Some("0"));
                for _ in 0..2 {
                    // authenticationEntries, actions: empty slices
                    p.write_string16(Some("android.content.pm.ParceledListSlice"));
                    p.write_i32(0);
                }
                p.write_i32(0); // remote entry
            } else {
                p.write_string16(Some("android.content.pm.ParceledListSlice"));
                p.write_i32(1);
                p.write_string16(Some("android.service.credentials.CreateEntry"));
                p.write_i32(1);
                p.write_i32(1);
                write_entry_slice(&mut p, "Save to the vault", "alice@example.org", &action);
                p.write_i32(0); // remote
            }
            cb.transact(F, &p, FLAG_ONEWAY).unwrap();
            0
        },
    })
}

/// The app's `IGetCredentialCallback`: records `(code, parcel)`.
fn fake_callback() -> (SpIBinder, Arc<Mutex<Vec<(u32, Parcel)>>>) {
    let calls: Arc<Mutex<Vec<(u32, Parcel)>>> = Default::default();
    let c2 = calls.clone();
    let b = SpIBinder::new_local(FnService {
        descriptor: "android.credentials.IGetCredentialCallback".into(),
        f: move |c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            let _ = d.read_interface_token();
            let rest = d.data_size() - d.data_position();
            let mut p = Parcel::new();
            p.append_from(d, d.data_position(), rest).unwrap();
            p.rewind();
            c2.lock().unwrap().push((c, p));
            0
        },
    });
    (b, calls)
}

struct Rig {
    svc: Arc<CredentialSvc>,
    bin: SpIBinder,
    selector: Arc<Selector>,
    launcher: Arc<Launcher>,
    seen: Arc<Mutex<Vec<String>>>,
    store: Arc<MemStore>,
}

fn rig(rubisco: bool) -> Rig {
    rig_with(rubisco, false)
}

fn rig_with(rubisco: bool, system: bool) -> Rig {
    let selector = Arc::new(Selector::default());
    let launcher = Arc::new(Launcher::default());
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let store = Arc::new(MemStore::default());
    let action = SpIBinder::new_local(FnService { descriptor: "android.content.IIntentSender".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
    let svc = CredentialSvc::new(CredHooks {
        pkg: Arc::new(Pkg { system }),
        binder: Arc::new(Binder(fake_provider(seen.clone(), action))),
        shell: selector.clone(),
        launcher: launcher.clone(),
        rubisco: rubisco.then(|| Arc::new(FakeRubisco) as Arc<dyn CredentialProviders>),
        store: store.clone(),
        signing: Arc::new(|p| if p == APP { vec![vec![1, 2, 3, 4]] } else { vec![] }),
        now_ms: Arc::new({
            let t = Instant::now();
            move || t.elapsed().as_millis() as u64
        }),
        spawn_ticker: false,
    });
    let bin = svc.binder();
    Rig { svc, bin, selector, launcher, seen, store }
}

fn get_request(p: &mut Parcel) {
    get_request_of(p, TYPE_PASSWORD)
}

fn get_request_of(p: &mut Parcel, ty: &str) {
    p.write_i32(1);
    p.write_i32(1); // one option
    p.write_i32(1);
    p.write_string8(Some(ty));
    Bundle::new().write_to_parcel(p);
    Bundle::new().write_to_parcel(p);
    p.write_bool(false);
    p.write_i32(0); // allowed providers
    Bundle::new().write_to_parcel(p); // data
    p.write_bool(true);
    p.write_string8(None);
}

fn execute_get(r: &Rig, cb: &SpIBinder) -> SpIBinder {
    execute_get_of(r, cb, TYPE_PASSWORD)
}

fn execute_get_of(r: &Rig, cb: &SpIBinder, ty: &str) -> SpIBinder {
    let mut p = Parcel::new();
    p.write_interface_token(DESCRIPTOR);
    get_request_of(&mut p, ty);
    p.write_strong_binder(Some(cb));
    p.write_string16(Some(APP));
    let mut reply = r.bin.transact(code::EXECUTE_GET_CREDENTIAL, &p, 0).expect("transact");
    rbbinder::Status::read_header(&mut reply).expect("no exception");
    reply.read_strong_binder().unwrap().expect("cancellation signal")
}

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let t = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The Bundle wire form rbtask keeps in `Intent.extras`.
fn wire(b: &Bundle) -> Vec<u8> {
    let mut p = Parcel::new();
    b.write_to_parcel(&mut p);
    p.data().to_vec()
}

fn credential_response(id: &str, pw: &str) -> Bundle {
    let mut data = Bundle::new();
    data.put_string("androidx.credentials.BUNDLE_KEY_ID", id);
    data.put_string("androidx.credentials.BUNDLE_KEY_PASSWORD", pw);
    let mut p = Parcel::new();
    p.write_i32(1); // GetCredentialResponse: typed Credential
    p.write_string8(Some(TYPE_PASSWORD));
    data.write_to_parcel(&mut p);
    let mut b = Bundle::new();
    b.put_parcelable_value(EXTRA_GET_CREDENTIAL_RESPONSE, ParcelableValue::from_bytes("android.credentials.GetCredentialResponse", p.data().to_vec()).unwrap());
    b
}

#[test]
fn get_credential_through_an_android_provider_and_its_entry_activity() {
    let r = rig(false);
    r.svc.set_enabled(&[format!("{PROV}/{CLS}")], &[]);
    let (cb, calls) = fake_callback();
    execute_get(&r, &cb);
    // the provider saw the caller's package, its signing info and the option
    let sel = wait("the selector", || r.selector.shown.lock().unwrap().first().cloned());
    assert_eq!(r.seen.lock().unwrap().as_slice(), [format!("get {APP} {TYPE_PASSWORD} id=0 signing=true")]);
    let (req, package, entries) = sel;
    assert_eq!(package, APP);
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].title.as_str(), entries[0].subtitle.as_str(), entries[0].provider.as_str()), ("alice@example.org", "Test vault", "label of org.example.provider"));
    // the user picks it: its PendingIntent is sent with the provider's request and our request id
    r.svc.selected(req, 0);
    let fill_in = wait("the launch", || r.launcher.launched.lock().unwrap().first().cloned());
    let ex = fill_in.extras.unwrap();
    assert_eq!(ex.get(EXTRA_REQUEST_ID), Some(&BValue::Long(req as i64)));
    match ex.get(EXTRA_GET_CREDENTIAL_REQUEST) {
        Some(BValue::Parcelable(pv)) => assert_eq!(pv.class_name, "android.service.credentials.GetCredentialRequest"),
        o => panic!("{o:?}"),
    }
    // the provider's activity finishes with the credential (what the result observer reports)
    let mut launch = Bundle::new();
    launch.put(EXTRA_REQUEST_ID, BValue::Long(req as i64));
    r.svc.activity_finished(&wire(&launch), -1, &wire(&credential_response("alice@example.org", "correct-horse")));
    let (code, mut p) = wait("the answer", || calls.lock().unwrap().first().map(|(c, p)| (*c, clone(p))));
    assert_eq!(code, F + 1, "IGetCredentialCallback.onResponse");
    assert_eq!(p.read_i32().unwrap(), 1);
    assert_eq!(p.read_i32().unwrap(), 1);
    assert_eq!(p.read_string8().unwrap().as_deref(), Some(TYPE_PASSWORD));
    let b = Bundle::read_from_parcel(&mut p).unwrap();
    assert_eq!(b.get_char_sequence("androidx.credentials.BUNDLE_KEY_ID").or(match b.get("androidx.credentials.BUNDLE_KEY_ID") { Some(BValue::String(s)) => Some(s.as_str()), _ => None }), Some("alice@example.org"));
    assert!(r.selector.hidden.lock().unwrap().contains(&req));
}

fn clone(p: &Parcel) -> Parcel {
    let mut q = Parcel::new();
    q.append_from(p, 0, p.data_size()).unwrap();
    q.rewind();
    q
}

#[test]
fn errors_reach_the_app() {
    let r = rig(false);
    let (cb, calls) = fake_callback();
    // no provider enabled
    execute_get(&r, &cb);
    let (code, mut p) = wait("the error", || calls.lock().unwrap().pop());
    assert_eq!(code, F + 2);
    assert_eq!(p.read_string16().unwrap().as_deref(), Some(ERR_GET_NO_CREDENTIAL));
    // the user closes the selector
    r.svc.set_enabled(&[format!("{PROV}/{CLS}")], &[]);
    execute_get(&r, &cb);
    let (req, _, _) = wait("the selector", || r.selector.shown.lock().unwrap().first().cloned());
    r.svc.dismissed(req);
    let (code, mut p) = wait("the error", || calls.lock().unwrap().pop());
    assert_eq!(code, F + 2);
    assert_eq!(p.read_string16().unwrap().as_deref(), Some(ERR_GET_USER_CANCELED));
    // the provider's activity ended without a response (back pressed)
    r.selector.shown.lock().unwrap().clear();
    execute_get(&r, &cb);
    let (req, _, _) = wait("the selector", || r.selector.shown.lock().unwrap().first().cloned());
    r.svc.selected(req, 0);
    wait("the launch", || r.launcher.launched.lock().unwrap().first().cloned());
    let mut launch = Bundle::new();
    launch.put(EXTRA_REQUEST_ID, BValue::Long(req as i64));
    r.svc.activity_finished(&wire(&launch), 0, &[]);
    let (code, mut p) = wait("the error", || calls.lock().unwrap().pop());
    assert_eq!(code, F + 2);
    assert_eq!(p.read_string16().unwrap().as_deref(), Some(ERR_GET_USER_CANCELED));
    // the provider's activity finished OK with an exception saying the user cancelled (microG's sign-in: the user left the login)
    r.selector.shown.lock().unwrap().clear();
    r.launcher.launched.lock().unwrap().clear();
    execute_get(&r, &cb);
    let (req, _, _) = wait("the selector", || r.selector.shown.lock().unwrap().first().cloned());
    r.svc.selected(req, 0);
    wait("the launch", || r.launcher.launched.lock().unwrap().first().cloned());
    let mut launch = Bundle::new();
    launch.put(EXTRA_REQUEST_ID, BValue::Long(req as i64));
    let mut res = Bundle::new();
    res.put(EXTRA_GET_CREDENTIAL_EXCEPTION, BValue::Serializable { class_name: "android.credentials.GetCredentialException".into(), data: b"\xac\xed\x00\x05sr\x00\x00android.credentials.GetCredentialException.TYPE_USER_CANCELED".to_vec() });
    r.svc.activity_finished(&wire(&launch), -1, &wire(&res));
    let (code, mut p) = wait("the error", || calls.lock().unwrap().pop());
    assert_eq!(code, F + 2);
    assert_eq!(p.read_string16().unwrap().as_deref(), Some(ERR_GET_USER_CANCELED));
    // an activity that is not ours is ignored
    r.svc.activity_finished(&wire(&Bundle::new()), -1, &[]);
}

#[test]
fn a_foreign_package_name_is_a_security_exception() {
    let r = rig(false);
    let (cb, _) = fake_callback();
    let mut p = Parcel::new();
    p.write_interface_token(DESCRIPTOR);
    get_request(&mut p);
    p.write_strong_binder(Some(&cb));
    p.write_string16(Some("com.victim.app"));
    let mut reply = r.bin.transact(code::EXECUTE_GET_CREDENTIAL, &p, 0).unwrap();
    // the test process runs as an ordinary uid: the check applies (uid 0 / 1000 / 2000 are the system's)
    let u = uid();
    let st = rbbinder::Status::read_header(&mut reply);
    if u != 0 && u != 1000 && u != 2000 {
        assert!(st.is_err(), "{st:?}");
    }
}

#[test]
fn rubisco_passwords_are_offered_filled_and_saved() {
    let r = rig(true);
    let (cb, calls) = fake_callback();
    execute_get(&r, &cb);
    let (req, _, entries) = wait("the selector", || r.selector.shown.lock().unwrap().first().cloned());
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].title.as_str(), entries[0].provider.as_str()), ("erin", "Rubisco"));
    r.svc.selected(req, 0);
    let (code, mut p) = wait("the answer", || calls.lock().unwrap().first().map(|(c, p)| (*c, clone(p))));
    assert_eq!(code, F + 1);
    assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap()), (1, 1));
    assert_eq!(p.read_string8().unwrap().as_deref(), Some(TYPE_PASSWORD));
    let b = Bundle::read_from_parcel(&mut p).unwrap();
    assert!(matches!(b.get("androidx.credentials.BUNDLE_KEY_PASSWORD"), Some(BValue::String(s)) if s == "erin-pw"));
}

#[test]
fn provider_choice_is_persisted_and_only_the_system_sets_it() {
    let r = rig(false);
    assert!(r.svc.enabled_providers().is_empty());
    r.svc.set_enabled(&[format!("{PROV}/{CLS}"), "gone.app/.X".into()], &[format!("{PROV}/{CLS}")]);
    assert_eq!(r.svc.enabled_providers(), vec![(PROV.to_string(), CLS.to_string())], "a provider that is not installed any more is dropped");
    assert!(r.store.get("credential_providers").unwrap().contains(PROV));
    // isEnabledCredentialProviderService / isServiceEnabled over the binder
    let mut p = Parcel::new();
    p.write_interface_token(DESCRIPTOR);
    p.write_i32(1);
    rbabi_intent::ComponentName::new(PROV, CLS).write_to_parcel(&mut p);
    p.write_string16(Some(APP));
    let mut rp = r.bin.transact(code::IS_ENABLED_CREDENTIAL_PROVIDER_SERVICE, &p, 0).unwrap();
    rbbinder::Status::read_header(&mut rp).unwrap();
    assert!(rp.read_bool().unwrap());
    let mut p = Parcel::new();
    p.write_interface_token(DESCRIPTOR);
    let mut rp = r.bin.transact(code::IS_SERVICE_ENABLED, &p, 0).unwrap();
    rbbinder::Status::read_header(&mut rp).unwrap();
    assert!(rp.read_bool().unwrap());
}

const GOOGLE_ID: &str = "com.google.android.libraries.identity.googleid.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL";

/// "Sign in with Google": a system provider (microG's `GoogleIdService`) is asked for a custom option type without the user having enabled it,
/// and is left out of password and passkey requests (and of everything when no system provider exists: `NoCredential`, the original bug).
#[test]
fn a_system_provider_answers_google_id_requests_without_being_enabled() {
    // nothing enabled, no system provider: the platform answers "no credential provider is enabled"
    let r = rig(false);
    let (cb, calls) = fake_callback();
    execute_get_of(&r, &cb, GOOGLE_ID);
    let (code, _) = wait("the error", || calls.lock().unwrap().first().map(|(c, p)| (*c, clone(p))));
    assert_eq!(code, F + 2, "IGetCredentialCallback.onError");
    assert!(r.selector.shown.lock().unwrap().is_empty());

    // a system provider is asked, for the custom type
    let r = rig_with(false, true);
    let (cb, _calls) = fake_callback();
    execute_get_of(&r, &cb, GOOGLE_ID);
    wait("the selector", || r.selector.shown.lock().unwrap().first().cloned());
    assert_eq!(r.seen.lock().unwrap().as_slice(), [format!("get {APP} {GOOGLE_ID} id=0 signing=true")]);

    // ... but not for a password request
    let r = rig_with(false, true);
    let (cb, calls) = fake_callback();
    execute_get(&r, &cb);
    let (code, _) = wait("the error", || calls.lock().unwrap().first().map(|(c, p)| (*c, clone(p))));
    assert_eq!(code, F + 2);
    assert!(r.seen.lock().unwrap().is_empty());
}

/// Two requests of one app for one provider (Claude asks twice at start): the provider's entry activity is a single instance, a second launch would be
/// merged into the running one and its request lost: the second entry waits until the first activity is over.
#[test]
fn a_second_launch_of_the_same_provider_waits_for_the_running_activity() {
    let r = rig(false);
    r.svc.set_enabled(&[format!("{PROV}/{CLS}")], &[]);
    let (cb1, _calls1) = fake_callback();
    let (cb2, calls2) = fake_callback();
    execute_get(&r, &cb1);
    let (req1, _, _) = wait("the first selector", || r.selector.shown.lock().unwrap().first().cloned());
    r.selector.shown.lock().unwrap().clear();
    execute_get(&r, &cb2);
    let (req2, _, _) = wait("the second selector", || r.selector.shown.lock().unwrap().first().cloned());
    assert_ne!(req1, req2);
    r.svc.selected(req1, 0);
    wait("the first launch", || (r.launcher.launched.lock().unwrap().len() == 1).then_some(()));
    r.svc.selected(req2, 0);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(r.launcher.launched.lock().unwrap().len(), 1, "the second launch waits: the provider's activity is still running");
    // the first activity ends (its request is still live: answered below), the second one starts
    let mut launch = Bundle::new();
    launch.put(EXTRA_REQUEST_ID, BValue::Long(req1 as i64));
    r.svc.activity_finished(&wire(&launch), -1, &wire(&credential_response("alice@example.org", "pw")));
    wait("the second launch", || (r.launcher.launched.lock().unwrap().len() == 2).then_some(()));
    let fill_in = r.launcher.launched.lock().unwrap()[1].clone();
    assert_eq!(fill_in.extras.unwrap().get(EXTRA_REQUEST_ID), Some(&BValue::Long(req2 as i64)));
    // and it is answered like any request
    let mut launch2 = Bundle::new();
    launch2.put(EXTRA_REQUEST_ID, BValue::Long(req2 as i64));
    r.svc.activity_finished(&wire(&launch2), -1, &wire(&credential_response("alice@example.org", "pw")));
    let (code, _) = wait("the answer", || calls2.lock().unwrap().first().map(|(c, p)| (*c, clone(p))));
    assert_eq!(code, F + 1, "IGetCredentialCallback.onResponse for the second request");
}
