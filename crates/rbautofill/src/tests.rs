//! Scenario tests of the session state machine (every rule cites the Android source in `core.rs`).

use std::cell::Cell;
use std::sync::Arc;

use crate::core::flags::*;
use crate::core::*;
use crate::model::*;
use crate::provider::*;

struct Env {
    now: Cell<u64>,
}
impl AutofillEnv for Env {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool {
        package.starts_with("org.example") && uid == 10001
    }
}

const PKG: &str = "org.example.app";
const SVC: &str = "org.example.vault";

fn id(v: i32) -> AutofillId {
    AutofillId::view(v)
}

fn android() -> ProviderChoice {
    ProviderChoice::Android { package: SVC.into(), class: format!("{SVC}.Fill") }
}

fn start_args(client: ClientId, focus: AutofillId) -> StartArgs {
    StartArgs {
        client,
        activity_token: Handle(7),
        app_callback: None,
        id: focus,
        bounds: Rect::default(),
        value: None,
        user: 0,
        uid: 10001,
        has_callback: false,
        flags: 0,
        component: Some((PKG.into(), format!("{PKG}.Main"))),
        compat_mode: false,
    }
}

/// A login form: user (1), password (2), both with hints.
fn login_structure() -> Arc<Structure> {
    let edit = |v: i32, hint: &str, it: i32| ViewNode {
        class_name: Some("android.widget.EditText".into()),
        autofill_id: Some(id(v)),
        autofill_hints: Some(vec![Some(hint.into())]),
        autofill_type: AUTOFILL_TYPE_TEXT,
        input_type: it,
        flags: if v == 1 { node_flags::FOCUSED } else { 0 },
        ..Default::default()
    };
    let root = ViewNode { children: vec![edit(1, "username", 1), edit(2, "password", 0x81)], ..Default::default() };
    Arc::new(Structure { task_id: 3, activity: Some((PKG.into(), format!("{PKG}.Main"))), windows: vec![WindowNode { x: 0, y: 0, width: 1080, height: 1920, title: None, display_id: 0, root }], ..Default::default() })
}

fn dataset(label: &str, user: &str, pass: &str) -> Dataset {
    Dataset {
        id: Some(label.into()),
        fields: vec![
            DatasetField { id: id(1), value: Some(Value::text(user)), label: Some(label.into()), kind: None },
            DatasetField { id: id(2), value: Some(Value::text(pass)), label: Some(label.into()), kind: None },
        ],
        label: Some(label.into()),
        ..Default::default()
    }
}

fn save_info() -> SaveInfo {
    SaveInfo { save_type: save_type::PASSWORD | save_type::USERNAME, required_ids: vec![id(2)], optional_ids: vec![id(1)], ..Default::default() }
}

struct T {
    c: AutofillCore,
    env: Env,
}

impl T {
    fn new(p: Option<ProviderChoice>) -> T {
        let mut c = AutofillCore::new(Config { inline_suggestions: false, ..Default::default() });
        if p.is_some() {
            c.set_provider(0, p);
        }
        c.take_effects();
        c.add_client(1, Some((PKG.into(), format!("{PKG}.Main"))), 0, 10001);
        T { c, env: Env { now: Cell::new(1000) } }
    }
    fn fx(&mut self) -> Vec<Effect> {
        self.c.take_effects()
    }
    fn start(&mut self) -> (i32, i32) {
        let s = self.c.start_session(&self.env, start_args(1, id(1)));
        assert_ne!(s, NO_SESSION);
        let fx = self.fx();
        let rid = fx.iter().find_map(|e| if let Effect::RequestStructure { request_id, .. } = e { Some(*request_id) } else { None }).expect("RequestStructure");
        (s, rid)
    }
    /// A session with a fill response of the given datasets, at the user name field.
    fn with_response(&mut self, datasets: Vec<Dataset>, save: Option<SaveInfo>) -> (i32, i32, Vec<Effect>) {
        let (s, rid) = self.start();
        self.c.structure_ready(&self.env, s, rid, Some(login_structure()));
        self.fx();
        self.c.fill_response(&self.env, s, rid, Some(Response { datasets, save_info: save, ..Default::default() }));
        let fx = self.fx();
        (s, rid, fx)
    }
}

fn shown(fx: &[Effect]) -> Option<SuggestionSet> {
    fx.iter().rev().find_map(|e| if let Effect::ShowSuggestions(s) = e { Some(s.clone()) } else { None })
}

#[test]
fn no_session_without_a_provider_or_for_a_foreign_package() {
    let mut t = T::new(None);
    assert_eq!(t.c.start_session(&t.env, start_args(1, id(1))), NO_SESSION);
    t.c.set_provider(0, Some(android()));
    t.fx();
    let mut a = start_args(1, id(1));
    a.uid = 10002; // another app claims the package
    assert_eq!(t.c.start_session(&t.env, a), NO_SESSION);
    let mut a = start_args(1, id(1));
    a.component = None;
    assert_eq!(t.c.start_session(&t.env, a), NO_SESSION);
    assert_eq!(t.c.session_count(), 0);
}

#[test]
fn add_client_reports_enabled_only_with_a_provider() {
    let mut c = AutofillCore::new(Config::default());
    assert_eq!(c.add_client(1, None, 0, 10001) & ADD_CLIENT_ENABLED, 0);
    c.set_provider(0, Some(android()));
    assert_eq!(c.add_client(2, None, 0, 10001) & ADD_CLIENT_ENABLED, ADD_CLIENT_ENABLED);
    // the provider changed: the client is told to reset
    let fx = c.take_effects();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientSetState { client: 1, flags } if flags & SET_STATE_ENABLED != 0 && flags & SET_STATE_RESET_SESSION != 0)));
}

#[test]
fn fill_flow_android_dataset_is_filled_when_chosen() {
    let mut t = T::new(Some(android()));
    let (s, rid) = t.start();
    assert!(rid >= 1);
    // the structure arrives: the service is asked, with one context focused on the user name
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    let fx = t.fx();
    let Some(Effect::CallFill { contexts, provider, request_id, .. }) = fx.iter().find(|e| matches!(e, Effect::CallFill { .. })) else { panic!("{fx:?}") };
    assert_eq!((*request_id, provider.clone(), contexts.len()), (rid, android(), 1));
    assert_eq!(contexts[0].focused, id(1));
    // the answer: two accounts
    t.c.fill_response(&t.env, s, rid, Some(Response { datasets: vec![dataset("alice", "alice@example.org", "pw-a"), dataset("bob", "bob", "pw-b")], save_info: Some(save_info()), ..Default::default() }));
    let fx = t.fx();
    // the client is told what to track for saving and filling
    let Some(Effect::ClientSetTrackedViews { savable, fillable, save_on_finish, .. }) = fx.iter().find(|e| matches!(e, Effect::ClientSetTrackedViews { .. })) else { panic!() };
    assert_eq!(savable.as_deref(), Some(&[id(2), id(1)][..]));
    assert_eq!(fillable.as_deref(), Some(&[id(1), id(2)][..]));
    assert!(*save_on_finish);
    let set = shown(&fx).expect("suggestions");
    assert_eq!(set.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["alice", "bob"]);
    assert_eq!(set.field, id(1));
    // the user taps the second row
    t.c.suggestion_chosen(&t.env, s, set.set_id, 1);
    let fx = t.fx();
    let Some(Effect::ClientAutofill { ids, values, session, hide_highlight, .. }) = fx.iter().find(|e| matches!(e, Effect::ClientAutofill { .. })) else { panic!("{fx:?}") };
    assert_eq!((*session, ids.clone(), *hide_highlight), (s, vec![id(1), id(2)], false));
    assert_eq!(values, &[Value::text("bob"), Value::text("pw-b")]);
    assert!(fx.iter().any(|e| matches!(e, Effect::HideSuggestions { .. })));
    assert_eq!(t.c.view_state(s, &id(2)), Some(ViewStateKind::Autofilled));
}

#[test]
fn a_stale_suggestion_set_is_ignored() {
    let mut t = T::new(Some(android()));
    let (s, _, fx) = t.with_response(vec![dataset("a", "a", "a")], None);
    let set = shown(&fx).unwrap();
    t.c.suggestion_chosen(&t.env, s, set.set_id + 5, 0);
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::ClientAutofill { .. })));
    t.c.suggestion_chosen(&t.env, s, set.set_id, 9); // no such row
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::ClientAutofill { .. })));
    t.c.suggestions_dismissed(s, set.set_id);
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::ClientAutofill { .. })));
}

#[test]
fn typed_text_filters_the_datasets() {
    let mut t = T::new(Some(android()));
    let (s, _, fx) = t.with_response(vec![dataset("alice", "alice", "x"), dataset("bob", "bob", "y")], None);
    assert_eq!(shown(&fx).unwrap().items.len(), 2);
    t.c.update_session(&t.env, s, id(1), Rect::default(), Some(Value::text("Al")), ACTION_VALUE_CHANGED, 0, 10001);
    let fx = t.fx();
    assert_eq!(shown(&fx).unwrap().items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["alice"]);
    t.c.update_session(&t.env, s, id(1), Rect::default(), Some(Value::text("zz")), ACTION_VALUE_CHANGED, 0, 10001);
    let fx = t.fx();
    assert!(shown(&fx).is_none());
    assert!(fx.iter().any(|e| matches!(e, Effect::HideSuggestions { .. })));
    // another app's uid cannot drive the session
    t.c.update_session(&t.env, s, id(1), Rect::default(), Some(Value::text("")), ACTION_VALUE_CHANGED, 0, 10002);
    assert!(t.fx().is_empty());
}

#[test]
fn response_authentication_then_datasets() {
    let mut t = T::new(Some(android()));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    let r = Response { authentication: Some(ResponseAuth { ids: vec![id(1), id(2)], sender: Handle(40), label: Some("Unlock vault".into()) }), save_info: Some(save_info()), ..Default::default() };
    t.c.fill_response(&t.env, s, rid, Some(r));
    let fx = t.fx();
    let set = shown(&fx).unwrap();
    assert_eq!((set.items[0].label.as_str(), set.items[0].kind), ("Unlock vault", SuggestionKind::Unlock));
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    let fx = t.fx();
    let Some(Effect::ClientAuthenticate { auth_id, sender, session, .. }) = fx.iter().find(|e| matches!(e, Effect::ClientAuthenticate { .. })) else { panic!("{fx:?}") };
    assert_eq!((*session, *sender), (s, Handle(40)));
    assert_eq!(request_of_authentication_id(*auth_id), rid);
    assert_eq!(dataset_of_authentication_id(*auth_id), AUTH_DATASET_UNDEFINED);
    // while the activity runs no suggestions are shown
    let auth_id = *auth_id;
    // the activity returns a response with datasets
    t.c.authentication_result(&t.env, s, auth_id, AuthResult::Response(Response { datasets: vec![dataset("alice", "alice", "pw")], ..Default::default() }), None);
    let fx = t.fx();
    assert_eq!(shown(&fx).unwrap().items[0].label, "alice");
}

#[test]
fn dataset_authentication_returns_a_dataset_that_is_filled() {
    let mut t = T::new(Some(android()));
    let mut locked = dataset("alice (locked)", "", "");
    locked.fields.iter_mut().for_each(|f| f.value = None);
    locked.authentication = Some(Handle(41));
    let (s, rid, fx) = t.with_response(vec![locked, dataset("bob", "bob", "pw")], None);
    let set = shown(&fx).unwrap();
    assert_eq!(set.items[0].kind, SuggestionKind::Unlock);
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    let fx = t.fx();
    let Some(Effect::ClientAuthenticate { auth_id, sender, .. }) = fx.iter().find(|e| matches!(e, Effect::ClientAuthenticate { .. })) else { panic!() };
    assert_eq!((request_of_authentication_id(*auth_id), dataset_of_authentication_id(*auth_id), *sender), (rid, 0, Handle(41)));
    let aid = *auth_id;
    t.c.authentication_result(&t.env, s, aid, AuthResult::Dataset(dataset("alice", "alice", "secret")), None);
    let fx = t.fx();
    let Some(Effect::ClientAutofill { values, .. }) = fx.iter().find(|e| matches!(e, Effect::ClientAutofill { .. })) else { panic!("{fx:?}") };
    assert_eq!(values, &[Value::text("alice"), Value::text("secret")]);
    // a result for a dataset that does not exist ends the session (`removeFromService`)
    t.c.authentication_result(&t.env, s, make_authentication_id(rid, 9), AuthResult::Dataset(dataset("x", "x", "x")), None);
    assert_eq!(t.c.session_count(), 0); // `removeFromService`: the session is gone
}

#[test]
fn null_response_finishes_the_session() {
    let mut t = T::new(Some(android()));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    t.c.fill_response(&t.env, s, rid, None);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientNotifyNoFillUi { finished_state, .. } if *finished_state == STATE_FINISHED)));
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionDestroyed { session } if *session == s)));
    assert_eq!(t.c.session_count(), 0);
}

#[test]
fn timeouts_and_missing_structures_fail_the_request() {
    let mut t = T::new(Some(android()));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, None);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientSetSessionFinished { state, .. } if *state == STATE_UNKNOWN_FAILED)));
    assert_eq!(t.c.session_count(), 0);
    // the service never answers
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    assert!(t.c.has_pending());
    t.env.now.set(1000 + 4000);
    t.c.tick(&t.env);
    assert_eq!(t.c.session_count(), 1);
    t.env.now.set(1000 + 6500);
    t.c.tick(&t.env);
    assert_eq!(t.c.session_count(), 0);
}

#[test]
fn disable_duration_ends_the_session_and_tells_the_client() {
    let mut t = T::new(Some(android()));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    t.c.fill_response(&t.env, s, rid, Some(Response { disable_duration_ms: 60_000, ..Default::default() }));
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientDisableAutofill { duration_ms: 60_000, .. })));
    assert_eq!(t.c.session_count(), 0);
}

#[test]
fn a_new_field_outside_every_response_starts_a_partition() {
    let mut t = T::new(Some(android()));
    let (s, _, _) = t.with_response(vec![dataset("a", "a", "a")], None);
    // field 3 is in no dataset: a new request
    t.c.update_session(&t.env, s, id(3), Rect::default(), None, ACTION_VIEW_ENTERED, 0, 10001);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::RequestStructure { request_id: 2, .. })), "{fx:?}");
    // field 2 is covered: the suggestions are shown again, no new request
    t.c.update_session(&t.env, s, id(2), Rect::default(), None, ACTION_VIEW_ENTERED, 0, 10001);
    let fx = t.fx();
    assert!(shown(&fx).is_some());
    assert!(fx.iter().all(|e| !matches!(e, Effect::RequestStructure { .. })));
    // an ignored id is not asked again
    let (s2, rid2) = t.start();
    t.c.structure_ready(&t.env, s2, rid2, Some(login_structure()));
    t.fx();
    t.c.fill_response(&t.env, s2, rid2, Some(Response { datasets: vec![dataset("a", "a", "a")], ignored_ids: vec![id(9)], ..Default::default() }));
    t.fx();
    t.c.update_session(&t.env, s2, id(9), Rect::default(), None, ACTION_VIEW_ENTERED, 0, 10001);
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::RequestStructure { .. })));
}

#[test]
fn view_exit_hides_and_a_manual_request_asks_again() {
    let mut t = T::new(Some(android()));
    let (s, _, _) = t.with_response(vec![dataset("a", "a", "a")], None);
    t.c.update_session(&t.env, s, id(1), Rect::default(), None, ACTION_VIEW_EXITED, 0, 10001);
    assert!(t.fx().iter().any(|e| matches!(e, Effect::HideSuggestions { .. })));
    t.c.update_session(&t.env, s, id(1), Rect::default(), None, ACTION_VIEW_ENTERED, FILL_MANUAL_REQUEST, 10001);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::RequestStructure { flags, .. } if flags & FILL_MANUAL_REQUEST != 0)));
}

#[test]
fn client_removal_and_provider_change_end_sessions() {
    let mut t = T::new(Some(android()));
    let (_s, _) = t.start();
    t.c.remove_client(1);
    assert_eq!(t.c.session_count(), 0);
    t.c.add_client(2, Some((PKG.into(), "x".into())), 0, 10001);
    let mut a = start_args(2, id(1));
    a.client = 2;
    let s = t.c.start_session(&t.env, a);
    assert_ne!(s, NO_SESSION);
    t.fx();
    t.c.set_provider(0, Some(ProviderChoice::Rubisco));
    let fx = t.fx();
    assert_eq!(t.c.session_count(), 0);
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientSetState { client: 2, flags } if flags & SET_STATE_RESET_SESSION != 0)));
    t.c.set_provider(0, None);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientSetState { flags, .. } if flags & SET_STATE_ENABLED == 0)));
}

#[test]
fn a_second_session_of_the_same_client_replaces_the_first() {
    let mut t = T::new(Some(android()));
    let (a, _) = t.start();
    let (b, _) = t.start();
    assert_ne!(a, b);
    assert_eq!(t.c.sessions_of_client(1), vec![b]);
}

// ---- saving -------------------------------------------------------------------------------------------------

fn type_into(t: &mut T, s: i32, v: i32, text: &str) {
    t.c.update_session(&t.env, s, id(v), Rect::default(), Some(Value::text(text)), ACTION_VALUE_CHANGED, 0, 10001);
}

#[test]
fn typed_credentials_are_offered_for_saving_and_sent_unsanitized() {
    let mut t = T::new(Some(android()));
    let (s, _, _) = t.with_response(vec![], Some(save_info()));
    type_into(&mut t, s, 1, "carol");
    type_into(&mut t, s, 2, "hunter2");
    t.fx();
    t.c.finish_session(&t.env, s, COMMIT_VIEW_CLICKED);
    let fx = t.fx();
    let Some(Effect::PromptSave(p)) = fx.iter().find(|e| matches!(e, Effect::PromptSave(_))) else { panic!("{fx:?}") };
    assert_eq!(p.package, PKG);
    // the prompt never carries the password; the user name is shown, the password is masked
    assert!(p.fields.iter().all(|(_, v)| v != "hunter2"));
    assert!(p.fields.iter().any(|(_, v)| v == "carol"));
    assert!(p.fields.iter().any(|(_, v)| v == "•••••••"));
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientSaveUiState { shown: true, .. })));
    t.c.save_decided(&t.env, s, true);
    let fx = t.fx();
    let Some(Effect::CallSave { contexts, dataset_ids, .. }) = fx.iter().find(|e| matches!(e, Effect::CallSave { .. })) else { panic!("{fx:?}") };
    assert!(dataset_ids.is_empty());
    let st = &contexts[0].structure;
    let pw = st.find(&id(2)).unwrap();
    assert_eq!(pw.autofill_value, Some(Value::text("hunter2")));
    assert!(pw.sanitized, "values the service must read are marked sanitized");
    assert_eq!(t.c.session_count(), 0);
}

#[test]
fn declined_empty_or_unchanged_credentials_are_not_saved() {
    // declined
    let mut t = T::new(Some(android()));
    let (s, _, _) = t.with_response(vec![], Some(save_info()));
    type_into(&mut t, s, 2, "pw");
    t.c.finish_session(&t.env, s, COMMIT_VIEW_CLICKED);
    t.fx();
    t.c.save_decided(&t.env, s, false);
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::CallSave { .. })));
    // required field empty
    let (s, _, _) = t.with_response(vec![], Some(save_info()));
    type_into(&mut t, s, 1, "only-user");
    t.fx();
    t.c.finish_session(&t.env, s, COMMIT_VIEW_CLICKED);
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::PromptSave(_))));
    // a dataset was used and nothing changed
    let mut t = T::new(Some(android()));
    let (s, _, fx) = t.with_response(vec![dataset("alice", "alice", "pw")], Some(save_info()));
    let set = shown(&fx).unwrap();
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    t.fx();
    t.c.finish_session(&t.env, s, COMMIT_VIEW_CLICKED);
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::PromptSave(_))));
    // ... and the user then changed the password: saving is offered, with the dataset id for the service
    let (s, _, fx) = t.with_response(vec![dataset("alice", "alice", "pw")], Some(save_info()));
    let set = shown(&fx).unwrap();
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    type_into(&mut t, s, 2, "new-pw");
    t.fx();
    t.c.finish_session(&t.env, s, COMMIT_VIEW_CLICKED);
    assert!(t.fx().iter().any(|e| matches!(e, Effect::PromptSave(_))));
    t.c.save_decided(&t.env, s, true);
    let fx = t.fx();
    let Some(Effect::CallSave { dataset_ids, .. }) = fx.iter().find(|e| matches!(e, Effect::CallSave { .. })) else { panic!() };
    assert_eq!(dataset_ids, &["alice".to_string()]);
}

#[test]
fn cancel_session_saves_nothing() {
    let mut t = T::new(Some(android()));
    let (s, _, _) = t.with_response(vec![], Some(save_info()));
    type_into(&mut t, s, 2, "pw");
    t.fx();
    t.c.cancel_session(s);
    let fx = t.fx();
    assert!(fx.iter().all(|e| !matches!(e, Effect::PromptSave(_) | Effect::CallSave { .. })));
    assert!(fx.iter().any(|e| matches!(e, Effect::CallSessionDestroyed { .. })));
}

// ---- the Rubisco provider ------------------------------------------------------------------------------------

fn cand(provider: &str, handle: &str, label: &str, user: &str) -> Candidate {
    Candidate { provider: provider.into(), handle: handle.into(), label: label.into(), username: Some(user.into()), has_password: true, has_otp: false, origin: Some("android:org.example.app".into()) }
}

#[test]
fn rubisco_provider_queries_fills_by_kind_and_never_keeps_secrets() {
    let mut t = T::new(Some(ProviderChoice::Rubisco));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    let fx = t.fx();
    let Some(Effect::RubiscoQuery { query, request_id, .. }) = fx.iter().find(|e| matches!(e, Effect::RubiscoQuery { .. })) else { panic!("{fx:?}") };
    assert_eq!(*request_id, rid);
    assert_eq!(query.package, PKG);
    assert_eq!(query.fields.iter().map(|f| f.kind).collect::<Vec<_>>(), [FieldKind::Username, FieldKind::Password]);
    assert!(!fx.iter().any(|e| matches!(e, Effect::CallFill { .. })), "no Android service is asked");
    t.c.rubisco_candidates(&t.env, s, rid, vec![cand("secretservice", "item/1", "Example", "alice"), cand("bw", "x", "Work", "alice@work")]);
    let fx = t.fx();
    let set = shown(&fx).unwrap();
    assert_eq!(set.provider_label, "rubisco");
    assert_eq!((set.items[0].label.as_str(), set.items[1].label.as_str()), ("Example", "Work"));
    // saving is possible: the response carries a SaveInfo over the password field
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientSetTrackedViews { savable: Some(v), .. } if v.contains(&id(2)))));
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    let fx = t.fx();
    let Some(Effect::RubiscoFill { provider, handle, dataset, .. }) = fx.iter().find(|e| matches!(e, Effect::RubiscoFill { .. })) else { panic!("{fx:?}") };
    assert_eq!((provider.as_str(), handle.as_str(), *dataset), ("secretservice", "item/1", 0));
    assert!(fx.iter().all(|e| !matches!(e, Effect::ClientAutofill { .. })), "nothing is filled before the provider authenticated the user");
    t.c.rubisco_secrets(s, rid, 0, Ok(Secrets { username: Some(Secret::new("alice")), password: Some(Secret::new("s3cret")), otp: None }));
    let fx = t.fx();
    let Some(Effect::ClientAutofill { ids, values, .. }) = fx.iter().find(|e| matches!(e, Effect::ClientAutofill { .. })) else { panic!("{fx:?}") };
    assert_eq!(ids, &[id(1), id(2)]);
    assert_eq!(values, &[Value::text("alice"), Value::text("s3cret")]);
    // a debug print of any effect never shows the secret
    assert!(!format!("{fx:?}").contains("s3cret"));
}

#[test]
fn rubisco_refusal_fills_nothing_and_a_screen_without_credentials_is_not_queried() {
    let mut t = T::new(Some(ProviderChoice::Rubisco));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    t.c.rubisco_candidates(&t.env, s, rid, vec![cand("p", "h", "Example", "alice")]);
    let set = shown(&t.fx()).unwrap();
    t.c.suggestion_chosen(&t.env, s, set.set_id, 0);
    t.fx();
    t.c.rubisco_secrets(s, rid, 0, Err(ProviderError::Cancelled));
    let fx = t.fx();
    assert!(fx.iter().all(|e| !matches!(e, Effect::ClientAutofill { .. })));
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientNotifyNoFillUi { .. })));
    // a form with no credential field
    let mut t = T::new(Some(ProviderChoice::Rubisco));
    let (s, rid) = t.start();
    let plain = Arc::new(Structure { windows: vec![WindowNode { x: 0, y: 0, width: 1, height: 1, title: None, display_id: 0, root: ViewNode { children: vec![ViewNode { class_name: Some("android.widget.EditText".into()), autofill_id: Some(id(1)), ..Default::default() }], ..Default::default() } }], ..Default::default() });
    t.c.structure_ready(&t.env, s, rid, Some(plain));
    let fx = t.fx();
    assert!(fx.iter().all(|e| !matches!(e, Effect::RubiscoQuery { .. })));
    assert_eq!(t.c.session_count(), 0);
}

#[test]
fn rubisco_candidates_only_fill_the_fields_they_have_a_value_for() {
    let mut t = T::new(Some(ProviderChoice::Rubisco));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    let mut only_pw = cand("p", "h", "PIN", "x");
    only_pw.username = None;
    t.c.rubisco_candidates(&t.env, s, rid, vec![only_pw]);
    let fx = t.fx();
    // focus is the user name field: the candidate has no user name, so it is not offered there
    assert!(shown(&fx).is_none());
    t.c.update_session(&t.env, s, id(2), Rect::default(), None, ACTION_VIEW_ENTERED, 0, 10001);
    assert_eq!(shown(&t.fx()).unwrap().items[0].label, "PIN");
}

#[test]
fn rubisco_save_after_the_user_typed_a_new_credential() {
    let mut t = T::new(Some(ProviderChoice::Rubisco));
    let (s, rid) = t.start();
    t.c.structure_ready(&t.env, s, rid, Some(login_structure()));
    t.fx();
    t.c.rubisco_candidates(&t.env, s, rid, vec![]);
    t.fx();
    type_into(&mut t, s, 1, "dave");
    type_into(&mut t, s, 2, "pw-d");
    t.fx();
    t.c.finish_session(&t.env, s, COMMIT_VIEW_CLICKED);
    let fx = t.fx();
    let Some(Effect::PromptSave(p)) = fx.iter().find(|e| matches!(e, Effect::PromptSave(_))) else { panic!("{fx:?}") };
    assert_eq!(p.provider_label, "rubisco");
    t.c.save_decided(&t.env, s, true);
    let fx = t.fx();
    let Some(Effect::RubiscoSave { candidate, .. }) = fx.iter().find(|e| matches!(e, Effect::RubiscoSave { .. })) else { panic!("{fx:?}") };
    assert_eq!(candidate.username.as_ref().map(|u| u.expose()), Some("dave"));
    assert_eq!(candidate.password.as_ref().map(|u| u.expose()), Some("pw-d"));
    assert_eq!(candidate.package, PKG);
    assert!(!format!("{candidate:?}").contains("pw-d"));
}

#[test]
fn provider_choice_parsing_and_session_ids() {
    assert_eq!(ProviderChoice::parse("org.example.vault/.Fill"), Some(ProviderChoice::Android { package: "org.example.vault".into(), class: "org.example.vault.Fill".into() }));
    assert_eq!(ProviderChoice::parse("a.b/c.d.E"), Some(ProviderChoice::Android { package: "a.b".into(), class: "c.d.E".into() }));
    assert_eq!(ProviderChoice::parse(RUBISCO_SERVICE), Some(ProviderChoice::Rubisco));
    assert_eq!(ProviderChoice::parse(""), None);
    assert_eq!(ProviderChoice::parse("null"), None);
    assert_eq!(ProviderChoice::parse("nonsense"), None);
    assert_eq!(ProviderChoice::Rubisco.flatten(), RUBISCO_SERVICE);
    // session ids are positive, never NO_SESSION, and unique
    let mut t = T::new(Some(android()));
    let mut seen = std::collections::HashSet::new();
    for client in 10..40u64 {
        t.c.add_client(client, Some((PKG.into(), "c".into())), 0, 10001);
        let mut a = start_args(client, id(1));
        a.client = client;
        let s = t.c.start_session(&t.env, a);
        assert!(s > 0 && s != NO_SESSION && seen.insert(s));
    }
}

#[test]
fn authentication_ids_roundtrip() {
    for (r, d) in [(1, 0), (7, 3), (123, AUTH_DATASET_UNDEFINED), (0x7ffe, 0xfffe)] {
        let a = make_authentication_id(r, d);
        assert_eq!((request_of_authentication_id(a), dataset_of_authentication_id(a)), (r, d));
    }
}

#[test]
fn secrets_are_wiped_and_redacted() {
    let s = Secret::new("hunter2");
    assert_eq!(format!("{s:?}"), "Secret(<7 bytes>)");
    assert_eq!(format!("{:?}", Value::text("hunter2")), "Text(Secret(<7 bytes>))");
    // sanitizing for the service hides what the user typed but keeps what the app marked as not sensitive
    let mut st = (*login_structure()).clone();
    st.windows[0].root.children[0].autofill_value = Some(Value::text("typed"));
    st.windows[0].root.children[1].autofill_value = Some(Value::text("autofilled"));
    st.windows[0].root.children[1].sanitized = true;
    let clean = st.sanitized_for_service();
    assert_eq!(clean.find(&id(1)).unwrap().autofill_value, None);
    assert_eq!(clean.find(&id(2)).unwrap().autofill_value, Some(Value::text("autofilled")));
}
