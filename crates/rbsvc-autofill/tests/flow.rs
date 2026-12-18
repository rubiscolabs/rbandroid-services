//! The whole binder face against fakes: an app's `AutofillManager` (calls built the way the Java client writes them), a fake
//! `AutofillService` app that pulls the structure through the channel and answers with a real `FillResponse` parcel, a recording
//! shell. Nothing here needs a binder driver (local binders).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbabi_intent::{Bundle, ComponentName, Intent};
use rbautofill::core::{Config, ProviderChoice, SavePrompt, SuggestionSet};
use rbautofill::model::*;
use rbbinder::binder::FnService;
use rbbinder::{Parcel, Parcelable, Remotable, SpIBinder, FIRST_CALL_TRANSACTION as F, FLAG_ONEWAY};
use rbsvc_autofill::assist::*;
use rbsvc_autofill::client::DESCRIPTOR as CLIENT;
use rbsvc_autofill::fill::*;
use rbsvc_autofill::manager::{code, DESCRIPTOR as MANAGER};
use rbsvc_autofill::service_proxy::{DESCRIPTOR as SERVICE, FILL_CALLBACK};
use rbsvc_autofill::traits::*;
use rbsvc_autofill::{AutofillSvc, Hooks};

const PKG: &str = "org.example.app";
const SVC: &str = "org.example.vault";
const CLS: &str = "org.example.vault.Fill";

fn uid() -> i32 {
    unsafe { libc::getuid() as i32 }
}

fn id(v: i32) -> AutofillId {
    AutofillId::view(v)
}

fn app_structure() -> Structure {
    let edit = |v: i32, hint: &str, it: i32, focused: bool| ViewNode {
        class_name: Some("android.widget.EditText".into()),
        flags: if focused { node_flags::FOCUSED } else { 0 },
        id: 0x7f01_0000 + v,
        id_entry: Some(format!("field{v}")),
        id_type: Some("id".into()),
        id_package: Some(PKG.into()),
        autofill_id: Some(id(v)),
        autofill_type: 1,
        autofill_hints: Some(vec![Some(hint.into())]),
        autofill_value: Some(Value::text(if v == 1 { "typed-by-user" } else { "" })),
        input_type: it,
        width: 900,
        height: 120,
        y: 100 * v,
        text: Some(NodeText { text: Some(Secret::new(if v == 1 { "typed-by-user" } else { "" })), size: 14.0, ..Default::default() }),
        ..Default::default()
    };
    let root = ViewNode { class_name: Some("android.widget.FrameLayout".into()), width: 1080, height: 1920, children: vec![edit(1, "username", 1, true), edit(2, "password", 0x81, false)], ..Default::default() };
    Structure { task_id: 5, activity: Some((PKG.into(), format!("{PKG}.Main"))), windows: vec![WindowNode { x: 0, y: 0, width: 1080, height: 1920, title: Some("Login".into()), display_id: 0, root }], ..Default::default() }
}

// ---- fakes -------------------------------------------------------------------------------------------------

struct Pkg;
impl PackageEnv for Pkg {
    fn package_uid(&self, package: &str) -> Option<i32> {
        (package == PKG || package == SVC).then(uid)
    }
    fn service_check(&self, package: &str, class: &str) -> ServiceCheck {
        if package == SVC && class == CLS {
            ServiceCheck { exists: true, enabled: true, permission: Some(PERM_BIND_AUTOFILL_SERVICE.into()) }
        } else if package == SVC && class == "org.example.vault.Open" {
            ServiceCheck { exists: true, enabled: true, permission: None }
        } else {
            ServiceCheck { exists: false, enabled: false, permission: None }
        }
    }
    fn app_label(&self, p: &str) -> Option<String> {
        Some(p.to_string())
    }
    fn autofill_services(&self) -> Vec<ServiceEntry> {
        vec![]
    }
    fn credential_services(&self) -> Vec<ServiceEntry> {
        vec![]
    }
}

/// The app side of the structure request: reports at once with a channel holding `app_structure()`.
struct App {
    requests: AtomicI32,
}
impl AssistRequester for App {
    fn request(&self, _t: &SpIBinder, _f: i32, done: Box<dyn FnOnce(Option<StructureHeader>) + Send>) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        // what the app's `ActivityThread` hands back: an unsanitized channel
        let channel = StructureChannel::new(Arc::new(app_structure()), false, Arc::new(|_| None));
        done(Some(StructureHeader { task_id: 5, activity: Some((PKG.into(), format!("{PKG}.Main"))), is_home: false, channel }));
    }
}

#[derive(Default)]
struct Shell {
    sets: Mutex<Vec<SuggestionSet>>,
    hidden: Mutex<Vec<u64>>,
    saves: Mutex<Vec<SavePrompt>>,
}
impl ShellAutofill for Shell {
    fn show_suggestions(&self, set: &SuggestionSet) {
        self.sets.lock().unwrap().push(set.clone());
    }
    fn hide_suggestions(&self, _s: i32, id: u64) {
        self.hidden.lock().unwrap().push(id);
    }
    fn prompt_save(&self, p: &SavePrompt) {
        self.saves.lock().unwrap().push(p.clone());
    }
}

/// What the fake service app saw.
#[derive(Default)]
struct Seen {
    fill: Mutex<Vec<(i32, Structure, Option<i32>)>>,
    save: Mutex<Vec<Structure>>,
    connected: Mutex<Vec<bool>>,
}

fn app_info() -> rbabi_app::ApplicationInfo {
    {
        let mut a = rbabi_app::ApplicationInfo::default();
        a.item.package_name = Some(SVC.into());
        a
    }
}

/// The `AutofillService` app: answers `onFillRequest` with the response built by `answer`.
fn fake_service(seen: Arc<Seen>, answer: Arc<dyn Fn(&mut Parcel, i32) + Send + Sync>) -> SpIBinder {
    SpIBinder::new_local(FnService {
        descriptor: SERVICE.to_string(),
        f: move |c: u32, d: &mut Parcel, _r: &mut Parcel, _fl: u32| {
            assert!(d.enforce_interface(SERVICE));
            match c {
                x if x == F => seen.connected.lock().unwrap().push(d.read_bool().unwrap()),
                x if x == F + 1 => {
                    // onFillRequest(in FillRequest, IFillCallback): FillRequest.<init>(Parcel)
                    assert_eq!(d.read_i32().unwrap(), 1);
                    let flg = d.read_i32().unwrap();
                    let request_id = d.read_i32().unwrap();
                    let n = d.read_i32().unwrap();
                    assert_eq!(n, 1);
                    assert_eq!(d.read_string16().unwrap().as_deref(), Some(FILL_CONTEXT_CLASS));
                    assert_eq!(d.read_i32().unwrap(), request_id); // FillContext.requestId
                    assert_eq!(d.read_i32().unwrap(), 1);
                    let h = read_structure_ref(d).unwrap();
                    let focused = read_autofill_id_typed(d).unwrap();
                    assert_eq!(focused, Some(id(1)));
                    d.read_string_array().unwrap(); // hints
                    if flg & 0x8 != 0 {
                        Bundle::read_nullable(d).unwrap();
                    }
                    let flags = d.read_i32().unwrap();
                    let inline = if flg & 0x20 != 0 {
                        assert_eq!(d.read_i32().unwrap(), 1);
                        let (max, host, display, specs) = read_inline_request(d).unwrap();
                        assert_eq!((host.as_str(), display, specs), ("com.rubisco.keyboard", 0, 1));
                        Some(max)
                    } else {
                        None
                    };
                    let cb = d.read_strong_binder().unwrap().unwrap();
                    // the service pulls the structure, then answers on the callback
                    struct NoStore;
                    impl HandleStore for NoStore {
                        fn put_bundle(&mut self, _b: Bundle) -> Handle {
                            Handle(0)
                        }
                        fn put_binder(&mut self, _b: SpIBinder) -> Handle {
                            Handle(0)
                        }
                    }
                    let s = pull(&h, &mut NoStore).unwrap();
                    seen.fill.lock().unwrap().push((flags, s, inline));
                    let mut p = Parcel::new();
                    p.write_interface_token(FILL_CALLBACK);
                    p.write_i32(1);
                    answer(&mut p, request_id);
                    cb.transact(F + 1, &p, FLAG_ONEWAY).unwrap();
                }
                x if x == F + 3 => {
                    // onSaveRequest(in SaveRequest, ISaveCallback): SaveRequest.<init>(Parcel)
                    assert_eq!(d.read_i32().unwrap(), 1);
                    let n = d.read_i32().unwrap();
                    assert_eq!(n, 1);
                    assert_eq!(d.read_i32().unwrap(), 1);
                    d.read_i32().unwrap();
                    assert_eq!(d.read_i32().unwrap(), 1);
                    let h = read_structure_ref(d).unwrap();
                    struct NoStore;
                    impl HandleStore for NoStore {
                        fn put_bundle(&mut self, _b: Bundle) -> Handle {
                            Handle(0)
                        }
                        fn put_binder(&mut self, _b: SpIBinder) -> Handle {
                            Handle(0)
                        }
                    }
                    seen.save.lock().unwrap().push(pull(&h, &mut NoStore).unwrap());
                }
                _ => {}
            }
            0
        },
    })
}

struct Binder(SpIBinder);
impl ServiceBinder for Binder {
    fn bind(&self, _u: i32, p: &str, c: &str, a: &str, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        assert_eq!((p, c, a), (SVC, CLS, "android.service.autofill.AutofillService"));
        done(Some(self.0.clone()));
    }
    fn unbind(&self, _u: i32, _p: &str, _c: &str) {}
}

/// The `IAutoFillManagerClient` of the app: records `(code, parcel)`.
struct Client {
    calls: Arc<Mutex<Vec<(u32, Parcel)>>>,
}
fn fake_client() -> (SpIBinder, Client) {
    let calls: Arc<Mutex<Vec<(u32, Parcel)>>> = Default::default();
    let c2 = calls.clone();
    let b = SpIBinder::new_local(FnService {
        descriptor: CLIENT.to_string(),
        f: move |c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            assert!(d.enforce_interface(CLIENT));
            let rest = d.data_size() - d.data_position();
            let mut p = Parcel::new();
            p.append_from(d, d.data_position(), rest).unwrap();
            p.rewind();
            c2.lock().unwrap().push((c, p));
            0
        },
    });
    (b, Client { calls })
}
impl Client {
    fn take(&self, code: u32) -> Vec<Parcel> {
        let mut g = self.calls.lock().unwrap();
        let (hit, rest): (Vec<_>, Vec<_>) = g.drain(..).partition(|(c, _)| *c == code);
        *g = rest;
        hit.into_iter().map(|(_, p)| p).collect()
    }
    fn wait(&self, code: u32) -> Parcel {
        let t = Instant::now();
        loop {
            if let Some(p) = self.take(code).into_iter().next() {
                return p;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "no call {code} ({:?})", self.calls.lock().unwrap().iter().map(|c| c.0).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn receiver() -> (SpIBinder, Arc<Mutex<Vec<i32>>>) {
    let got: Arc<Mutex<Vec<i32>>> = Default::default();
    let g2 = got.clone();
    let b = SpIBinder::new_local(FnService {
        descriptor: "com.android.internal.os.IResultReceiver".into(),
        f: move |_c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            assert!(d.enforce_interface("com.android.internal.os.IResultReceiver"));
            g2.lock().unwrap().push(d.read_i32().unwrap());
            0
        },
    });
    (b, got)
}

struct Rig {
    svc: Arc<AutofillSvc>,
    mgr: SpIBinder,
    shell: Arc<Shell>,
    seen: Arc<Seen>,
    store: Arc<MemStore>,
    client: SpIBinder,
    calls: Client,
}

fn rig(answer: Arc<dyn Fn(&mut Parcel, i32) + Send + Sync>, inline: bool) -> Rig {
    let shell = Arc::new(Shell::default());
    let seen = Arc::new(Seen::default());
    let store = Arc::new(MemStore::default());
    let svc = AutofillSvc::new(Hooks {
        pkg: Arc::new(Pkg),
        assist: Arc::new(App { requests: AtomicI32::new(0) }),
        binder: Arc::new(Binder(fake_service(seen.clone(), answer))),
        shell: shell.clone(),
        rubisco: None,
        store: store.clone(),
        now_ms: Arc::new({
            let t = Instant::now();
            move || t.elapsed().as_millis() as u64
        }),
        config: Config { inline_suggestions: inline, ..Default::default() },
        spawn_ticker: false,
    });
    let mgr = svc.binder();
    let (client, calls) = fake_client();
    Rig { svc, mgr, shell, seen, store, client, calls }
}

fn call(mgr: &SpIBinder, c: u32, f: impl FnOnce(&mut Parcel)) {
    let mut p = Parcel::new();
    p.write_interface_token(MANAGER);
    f(&mut p);
    mgr.transact(c, &p, FLAG_ONEWAY).unwrap();
}

fn typed_component(p: &mut Parcel, pkg: &str, cls: &str) {
    p.write_i32(1);
    ComponentName::new(pkg, cls).write_to_parcel(p);
}

impl Rig {
    fn add_client(&self) -> i32 {
        let (r, got) = receiver();
        call(&self.mgr, code::ADD_CLIENT, |p| {
            p.write_strong_binder(Some(&self.client));
            typed_component(p, PKG, &format!("{PKG}.Main"));
            p.write_i32(0);
            p.write_strong_binder(Some(&r));
            p.write_bool(false);
        });
        let v = got.lock().unwrap().first().copied().expect("addClient result");
        v
    }
    fn start_session(&self) -> i32 {
        let (r, got) = receiver();
        let token = SpIBinder::new_local(FnService { descriptor: "token".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        call(&self.mgr, code::START_SESSION, |p| {
            p.write_strong_binder(Some(&token));
            p.write_strong_binder(Some(&self.client));
            write_autofill_id_typed(p, Some(&id(1)));
            p.write_i32(1);
            rbabi_base::Rect::new(0, 0, 900, 120).write_to_parcel(p);
            write_value_typed(p, Some(&Value::text("")));
            p.write_i32(0);
            p.write_bool(false);
            p.write_i32(0);
            typed_component(p, PKG, &format!("{PKG}.Main"));
            p.write_bool(false);
            p.write_strong_binder(Some(&r));
        });
        let v = got.lock().unwrap().first().copied().expect("startSession result");
        v
    }
    fn update(&self, session: i32, view: i32, value: Option<&str>, action: i32) {
        call(&self.mgr, code::UPDATE_SESSION, |p| {
            p.write_i32(session);
            write_autofill_id_typed(p, Some(&id(view)));
            p.write_i32(1);
            rbabi_base::Rect::new(0, 0, 900, 120).write_to_parcel(p);
            write_value_typed(p, value.map(Value::text).as_ref());
            p.write_i32(action);
            p.write_i32(0);
            p.write_i32(0);
        });
    }
    fn wait_sets(&self, n: usize) -> Vec<SuggestionSet> {
        let t = Instant::now();
        loop {
            let s = self.shell.sets.lock().unwrap().clone();
            if s.len() >= n {
                return s;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "suggestions: {:?}\nlog:\n{}", s, self.svc.log_lines().join("\n"));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn simple_answer(datasets: Vec<(&'static str, &'static str, &'static str)>, save: bool) -> Arc<dyn Fn(&mut Parcel, i32) + Send + Sync> {
    Arc::new(move |p: &mut Parcel, rid: i32| {
        let ai = app_info();
        let ds: Vec<DatasetFixture> = datasets
            .iter()
            .map(|(label, user, pass)| DatasetFixture { id: label, fields: vec![(id(1), Some(Value::text(*user)), *label), (id(2), Some(Value::text(*pass)), *label)], menu: label, authentication: None })
            .collect();
        let ids = [id(2)];
        write_fill_response_fixture(p, &ai, &ds, save.then_some((save_type::PASSWORD, &ids[..], 0)), None, rid);
    })
}

// ---- the tests -----------------------------------------------------------------------------------------------

#[test]
fn end_to_end_fill_through_every_binder_hop() {
    let r = rig(simple_answer(vec![("alice", "alice@example.org", "pw-a"), ("bob", "bob", "pw-b")], true), false);
    // no service selected: addClient says "disabled", startSession says "no session"
    assert_eq!(r.add_client() & 1, 0);
    assert_eq!(r.start_session(), NO_SESSION);
    r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: CLS.into() })).unwrap();
    assert_eq!(r.store.get("autofill_service").as_deref(), Some(&format!("{SVC}/{CLS}")[..]));
    // the client was told the state changed
    let mut st = r.calls.wait(F);
    assert_eq!(st.read_i32().unwrap() & 1, 1);
    assert_eq!(r.add_client() & 1, 1);
    let s = r.start_session();
    assert_ne!(s, NO_SESSION);
    // the service saw the structure with what the user typed hidden, and got connected
    let sets = r.wait_sets(1);
    assert_eq!(sets[0].items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["alice", "bob"]);
    assert_eq!(sets[0].package, PKG);
    let fill = r.seen.fill.lock().unwrap();
    let (_, st, inline) = &fill[0];
    assert_eq!(*inline, None);
    assert_eq!(st.windows[0].title.as_deref(), Some("Login"));
    let user = st.find(&id(1)).unwrap();
    assert_eq!(user.autofill_value, None, "the text the user typed is not for the service");
    assert_eq!(user.text.as_ref().unwrap().text.as_ref().unwrap().expose(), "");
    assert_eq!(user.id_entry.as_deref(), Some("field1"));
    assert_eq!(user.autofill_hints, Some(vec![Some("username".to_string())]));
    assert!(user.is_focused());
    drop(fill);
    assert_eq!(r.seen.connected.lock().unwrap().as_slice(), &[true]);
    // tracked views were set (savable: the password)
    let mut tv = r.calls.wait(F + 6);
    assert_eq!(tv.read_i32().unwrap(), s);
    // the user picks "bob"
    r.svc.suggestion_chosen(s, sets[0].set_id, 1);
    let mut a = r.calls.wait(F + 1);
    assert_eq!(a.read_i32().unwrap(), s);
    let n = a.read_i32().unwrap();
    assert_eq!(n, 2);
    let mut ids = Vec::new();
    for _ in 0..n {
        assert_eq!(a.read_i32().unwrap(), 1);
        ids.push(read_autofill_id(&mut a).unwrap());
    }
    assert_eq!(ids, [id(1), id(2)]);
    assert_eq!(a.read_i32().unwrap(), 2);
    let v0 = {
        a.read_i32().unwrap();
        read_value(&mut a).unwrap()
    };
    let v1 = {
        a.read_i32().unwrap();
        read_value(&mut a).unwrap()
    };
    assert_eq!((v0, v1), (Value::text("bob"), Value::text("pw-b")));
    assert!(!a.read_bool().unwrap(), "two fields: the highlight stays");
}

#[test]
fn authentication_of_a_response_round_trips_through_the_client_and_the_activity_result() {
    // the service answers with a response that needs authentication; the "activity" later returns a response with a dataset
    let sender = SpIBinder::new_local(FnService { descriptor: "android.content.IIntentSender".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
    let s2 = sender.clone();
    let answer: Arc<dyn Fn(&mut Parcel, i32) + Send + Sync> = Arc::new(move |p: &mut Parcel, rid: i32| {
        let ids = [id(1), id(2)];
        write_fill_response_fixture(p, &app_info(), &[], None, Some((&ids[..], &s2, "Unlock the vault")), rid);
    });
    let r = rig(answer, false);
    r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: CLS.into() })).unwrap();
    r.add_client();
    r.calls.take(F);
    let s = r.start_session();
    let sets = r.wait_sets(1);
    assert_eq!(sets[0].items[0].label, "Unlock the vault");
    assert_eq!(sets[0].items[0].kind, rbautofill::SuggestionKind::Unlock);
    r.svc.suggestion_chosen(s, sets[0].set_id, 0);
    // authenticate(sessionId, authId, IntentSender, fillInIntent, inline)
    let mut a = r.calls.wait(F + 5);
    assert_eq!(a.read_i32().unwrap(), s);
    let auth_id = a.read_i32().unwrap();
    assert_eq!(dataset_of_authentication_id(auth_id), AUTH_DATASET_UNDEFINED);
    assert_eq!(a.read_i32().unwrap(), 1);
    assert!(a.read_strong_binder().unwrap().unwrap().ptr_eq(&sender));
    assert_eq!(a.read_i32().unwrap(), 1);
    // the fill-in intent carries the structure (key, class name, words, channel binder): a Java reader gets an `AssistStructure`
    let raw = a.data()[a.data_position()..].to_vec();
    let utf16 = |s: &str| s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>();
    let has = |needle: &[u8]| raw.windows(needle.len()).any(|w| w == needle);
    assert!(has(&utf16("android.view.autofill.extra.ASSIST_STRUCTURE")) && has(&utf16("android.app.assist.AssistStructure")));
    assert!(a.has_binders());
    // the activity returns FillResponse(dataset "carol") in the result bundle
    let mut body = Parcel::new();
    let ids = [id(2)];
    let _ = ids;
    let ds = [DatasetFixture { id: "carol", fields: vec![(id(1), Some(Value::text("carol")), "carol"), (id(2), Some(Value::text("pw-c")), "carol")], menu: "carol", authentication: None }];
    write_fill_response_fixture(&mut body, &app_info(), &ds, None, None, 0);
    let mut result = Bundle::new();
    let pv = rbabi_intent::ParcelableValue::from_bytes("android.service.autofill.FillResponse", body.data().to_vec()).unwrap();
    result.put_parcelable_value("android.view.autofill.extra.AUTHENTICATION_RESULT", pv);
    call(&r.mgr, code::SET_AUTHENTICATION_RESULT, |p| {
        p.write_i32(1);
        result.write_to_parcel(p);
        p.write_i32(s);
        p.write_i32(auth_id);
        p.write_i32(0);
    });
    let sets = r.wait_sets(2);
    assert_eq!(sets[1].items[0].label, "carol");
}

#[test]
fn typed_credentials_reach_the_service_in_a_save_request() {
    let r = rig(simple_answer(vec![], true), false);
    r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: CLS.into() })).unwrap();
    r.add_client();
    let s = r.start_session();
    // wait for the response (tracked views)
    r.calls.wait(F + 6);
    r.update(s, 1, Some("dave"), 4);
    r.update(s, 2, Some("hunter2"), 4);
    call(&r.mgr, code::FINISH_SESSION, |p| {
        p.write_i32(s);
        p.write_i32(0);
        p.write_i32(3);
    });
    let t = Instant::now();
    while r.shell.saves.lock().unwrap().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(5), "{}", r.svc.log_lines().join("\n"));
        std::thread::sleep(Duration::from_millis(10));
    }
    let prompt = r.shell.saves.lock().unwrap()[0].clone();
    assert_eq!(prompt.session, s);
    assert!(!format!("{prompt:?}").contains("hunter2"));
    r.svc.save_decided(s, true);
    let t = Instant::now();
    while r.seen.save.lock().unwrap().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(5), "{}", r.svc.log_lines().join("\n"));
        std::thread::sleep(Duration::from_millis(10));
    }
    let st = r.seen.save.lock().unwrap()[0].clone();
    assert_eq!(st.find(&id(2)).unwrap().autofill_value, Some(Value::text("hunter2")));
    assert_eq!(st.find(&id(1)).unwrap().autofill_value, Some(Value::text("dave")));
}

#[test]
fn only_a_valid_service_can_be_selected_and_the_choice_is_persisted() {
    let r = rig(simple_answer(vec![], false), false);
    let err = r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: "org.example.vault.Open".into() })).unwrap_err();
    assert!(err.contains("BIND_AUTOFILL_SERVICE"), "{err}");
    assert!(r.svc.set_service(Some(ProviderChoice::Android { package: "no.such".into(), class: "X".into() })).is_err());
    assert!(r.svc.set_service(Some(ProviderChoice::Rubisco)).is_err(), "no Rubisco providers are wired in this rig");
    assert_eq!(r.svc.provider(), None);
    r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: CLS.into() })).unwrap();
    r.svc.set_service(None).unwrap();
    assert_eq!(r.store.get("autofill_service"), None);
}

#[test]
fn inline_request_is_written_when_enabled() {
    let r = rig(simple_answer(vec![("alice", "a", "b")], false), true);
    r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: CLS.into() })).unwrap();
    r.add_client();
    r.start_session();
    r.wait_sets(1);
    assert_eq!(r.seen.fill.lock().unwrap()[0].2, Some(5), "InlineSuggestionsRequest.maxSuggestionCount");
}

#[test]
fn service_answers_to_the_auxiliary_calls_of_the_client() {
    let r = rig(simple_answer(vec![], false), false);
    let (rx, got) = receiver();
    r.svc.set_service(Some(ProviderChoice::Android { package: SVC.into(), class: CLS.into() })).unwrap();
    call(&r.mgr, code::IS_SERVICE_ENABLED, |p| {
        p.write_i32(0);
        p.write_string16(Some(SVC));
        p.write_strong_binder(Some(&rx));
    });
    call(&r.mgr, code::IS_SERVICE_ENABLED, |p| {
        p.write_i32(0);
        p.write_string16(Some("other.app"));
        p.write_strong_binder(Some(&rx));
    });
    call(&r.mgr, code::IS_SERVICE_SUPPORTED, |p| {
        p.write_i32(0);
        p.write_strong_binder(Some(&rx));
    });
    call(&r.mgr, code::GET_AUTOFILL_SERVICE_COMPONENT_NAME, |p| p.write_strong_binder(Some(&rx)));
    assert_eq!(*got.lock().unwrap(), vec![1, 0, 1, 0]);
    // an unknown code is refused, a foreign interface token too
    let mut p = Parcel::new();
    p.write_interface_token(MANAGER);
    assert!(r.mgr.transact(F + 99, &p, FLAG_ONEWAY).is_err());
    let mut p = Parcel::new();
    p.write_interface_token("not.the.manager");
    assert!(r.mgr.transact(code::CANCEL_SESSION, &p, FLAG_ONEWAY).is_err());
}
