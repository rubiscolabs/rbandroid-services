//! Credential Manager (`ICredentialManager`, Android 14+ passkeys and passwords): the request state machine.
//!
//! One request = an app's `getCredential` / `createCredential`. The core fans it out to the providers (Android `CredentialProviderService`
//! apps, and the Rubisco providers for passwords), collects their entries, hands the list to the shell's selector, and turns the choice
//! into an answer: an Android entry is a `PendingIntent` that the adapter launches and follows until its activity finishes with a response;
//! a Rubisco entry is filled with `CredentialProviders::fill`. Reference: `services/credentials/java/com/android/server/credentials/
//! {CredentialManagerService, GetRequestSession, CreateRequestSession, ProviderGetSession, ProviderCreateSession, RequestSession}.java`
//! (not in the checkout: behaviour from `core/java/android/credentials` and `service/credentials`, the documented flow).

use std::collections::{BTreeMap, BTreeSet};

use crate::model::Handle;

pub const ERR_GET_UNKNOWN: &str = "android.credentials.GetCredentialException.TYPE_UNKNOWN";
pub const ERR_GET_NO_CREDENTIAL: &str = "android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL";
pub const ERR_GET_USER_CANCELED: &str = "android.credentials.GetCredentialException.TYPE_USER_CANCELED";
pub const ERR_GET_INTERRUPTED: &str = "android.credentials.GetCredentialException.TYPE_INTERRUPTED";
pub const ERR_CREATE_UNKNOWN: &str = "android.credentials.CreateCredentialException.TYPE_UNKNOWN";
pub const ERR_CREATE_NO_OPTIONS: &str = "android.credentials.CreateCredentialException.TYPE_NO_CREATE_OPTIONS";
pub const ERR_CREATE_USER_CANCELED: &str = "android.credentials.CreateCredentialException.TYPE_USER_CANCELED";
pub const TYPE_PASSWORD: &str = "android.credentials.TYPE_PASSWORD_CREDENTIAL";

pub type ReqId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReqKind {
    Get,
    Create,
}

/// Who offers an entry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Android { package: String, class: String },
    /// The Rubisco providers (passwords only).
    Rubisco,
}

impl Source {
    pub fn key(&self) -> String {
        match self {
            Source::Android { package, class } => format!("{package}/{class}"),
            Source::Rubisco => "rubisco".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Credential,
    /// `CreateEntry`: "save to ...".
    Create,
    /// `Action`: "manage passwords".
    Action,
    /// `authenticationEntries`: a locked provider.
    Authentication,
    Remote,
}

/// What the selector shows for one entry.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryView {
    pub provider: String,
    pub title: String,
    pub subtitle: String,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub view: EntryView,
    pub source: Source,
    /// The `PendingIntent` binder of an Android entry.
    pub intent: Option<Handle>,
    /// A Rubisco entry: `(provider, handle)` for `fill`.
    pub rubisco: Option<(String, String)>,
    /// `CredentialEntry.getBeginGetCredentialOptionId`.
    pub option_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CredEffect {
    /// Ask a provider (Android: `onBeginGetCredential` / `onBeginCreateCredential`; Rubisco: query the registry); the answer is `provider_done`.
    Query { req: ReqId, source: Source, kind: ReqKind },
    /// Show the selector.
    Show { req: ReqId, package: String, kind: ReqKind, entries: Vec<EntryView> },
    /// Close the selector.
    Hide { req: ReqId },
    /// Launch an Android entry's `PendingIntent` (the answer is `launch_finished`).
    Launch { req: ReqId, entry: Entry },
    /// `CredentialProviders::fill` for a Rubisco entry (the answer is `rubisco_filled`).
    RubiscoFill { req: ReqId, provider: String, handle: String },
    /// Answer the app.
    Succeed { req: ReqId },
    Fail { req: ReqId, error_type: String, message: String },
    /// The request is over: the adapter drops what it keeps.
    Done { req: ReqId },
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Collecting,
    Selecting,
    Launched(usize),
}

struct Req {
    kind: ReqKind,
    package: String,
    waiting: BTreeSet<String>,
    entries: Vec<Entry>,
    stage: Stage,
    deadline: u64,
}

pub struct CredCore {
    next: ReqId,
    reqs: BTreeMap<ReqId, Req>,
    effects: Vec<CredEffect>,
    /// How long providers may take to answer `onBeginGetCredential`.
    pub query_timeout_ms: u64,
    /// How long the selector / the provider's activity may stay open.
    pub user_timeout_ms: u64,
}

impl Default for CredCore {
    fn default() -> Self {
        CredCore { next: 1, reqs: BTreeMap::new(), effects: Vec::new(), query_timeout_ms: 5_000, user_timeout_ms: 5 * 60_000 }
    }
}

impl CredCore {
    pub fn take_effects(&mut self) -> Vec<CredEffect> {
        std::mem::take(&mut self.effects)
    }

    pub fn active(&self) -> usize {
        self.reqs.len()
    }

    fn error_for(kind: ReqKind, no_entries: bool) -> &'static str {
        match (kind, no_entries) {
            (ReqKind::Get, true) => ERR_GET_NO_CREDENTIAL,
            (ReqKind::Create, true) => ERR_CREATE_NO_OPTIONS,
            (ReqKind::Get, false) => ERR_GET_USER_CANCELED,
            (ReqKind::Create, false) => ERR_CREATE_USER_CANCELED,
        }
    }

    fn finish(&mut self, req: ReqId, fx: CredEffect) {
        if self.reqs.remove(&req).is_some() {
            self.effects.push(CredEffect::Hide { req });
            self.effects.push(fx);
            self.effects.push(CredEffect::Done { req });
        }
    }

    fn fail(&mut self, req: ReqId, error_type: &str, message: &str) {
        self.finish(req, CredEffect::Fail { req, error_type: error_type.into(), message: message.into() });
    }

    /// A request from `package`: the providers to ask. No provider: the app is told at once.
    pub fn begin(&mut self, kind: ReqKind, package: &str, sources: Vec<Source>, now: u64) -> ReqId {
        let id = self.next;
        self.next += 1;
        if sources.is_empty() {
            self.reqs.insert(id, Req { kind, package: package.into(), waiting: BTreeSet::new(), entries: vec![], stage: Stage::Collecting, deadline: now });
            self.fail(id, Self::error_for(kind, true), "no credential provider is enabled");
            return id;
        }
        let waiting = sources.iter().map(Source::key).collect();
        self.reqs.insert(id, Req { kind, package: package.into(), waiting, entries: vec![], stage: Stage::Collecting, deadline: now + self.query_timeout_ms });
        for s in sources {
            self.effects.push(CredEffect::Query { req: id, source: s, kind });
        }
        id
    }

    /// A provider answered (an empty list is "nothing for you").
    pub fn provider_done(&mut self, req: ReqId, source: &Source, entries: Vec<Entry>, now: u64) {
        let Some(r) = self.reqs.get_mut(&req) else { return };
        if r.stage != Stage::Collecting || !r.waiting.remove(&source.key()) {
            return;
        }
        r.entries.extend(entries);
        if r.waiting.is_empty() {
            self.show(req, now);
        }
    }

    fn show(&mut self, req: ReqId, now: u64) {
        let user_deadline = now + self.user_timeout_ms;
        let Some(r) = self.reqs.get_mut(&req) else { return };
        if r.entries.is_empty() {
            let k = r.kind;
            return self.fail(req, Self::error_for(k, true), "no credential matches");
        }
        r.stage = Stage::Selecting;
        r.deadline = user_deadline;
        let (package, kind, entries) = (r.package.clone(), r.kind, r.entries.iter().map(|e| e.view.clone()).collect());
        self.effects.push(CredEffect::Show { req, package, kind, entries });
    }

    /// The user picked entry `index` of the list that was shown.
    pub fn select(&mut self, req: ReqId, index: usize, now: u64) {
        let deadline = now + self.user_timeout_ms;
        let Some(r) = self.reqs.get_mut(&req) else { return };
        if r.stage != Stage::Selecting {
            return;
        }
        let Some(e) = r.entries.get(index).cloned() else { return };
        r.stage = Stage::Launched(index);
        r.deadline = deadline;
        match (&e.rubisco, &e.intent) {
            (Some((p, h)), _) => self.effects.push(CredEffect::RubiscoFill { req, provider: p.clone(), handle: h.clone() }),
            (None, Some(_)) => self.effects.push(CredEffect::Launch { req, entry: e }),
            (None, None) => {
                let k = r.kind;
                self.fail(req, ERR_GET_UNKNOWN.replace("Get", if k == ReqKind::Get { "Get" } else { "Create" }).as_str(), "the entry cannot be opened");
            }
        }
    }

    /// The provider's activity (or the Rubisco fill) produced the answer: the adapter has it; the app is answered.
    pub fn answered(&mut self, req: ReqId) {
        self.finish(req, CredEffect::Succeed { req });
    }

    /// The provider's activity ended without a usable response (`TYPE_USER_CANCELED` when the user backed out).
    pub fn launch_failed(&mut self, req: ReqId, canceled: bool, message: &str) {
        let Some(r) = self.reqs.get(&req) else { return };
        let k = r.kind;
        let t = if canceled {
            Self::error_for(k, false)
        } else if k == ReqKind::Get {
            ERR_GET_UNKNOWN
        } else {
            ERR_CREATE_UNKNOWN
        };
        self.fail(req, t, message);
    }

    /// The user closed the selector.
    pub fn dismissed(&mut self, req: ReqId) {
        let Some(r) = self.reqs.get(&req) else { return };
        let k = r.kind;
        self.fail(req, Self::error_for(k, false), "the user cancelled the request");
    }

    /// The app cancelled (`CancellationSignal`) or died.
    pub fn cancelled(&mut self, req: ReqId) {
        if self.reqs.remove(&req).is_some() {
            self.effects.push(CredEffect::Hide { req });
            self.effects.push(CredEffect::Done { req });
        }
    }

    /// A provider failed (`onFailure`, died): its entries are not coming.
    pub fn provider_failed(&mut self, req: ReqId, source: &Source, now: u64) {
        self.provider_done(req, source, vec![], now);
    }

    /// Timeouts: collecting stops waiting for slow providers; a selector or activity left open too long ends the request.
    pub fn tick(&mut self, now: u64) {
        let late: Vec<(ReqId, Stage)> = self.reqs.iter().filter(|(_, r)| now >= r.deadline).map(|(k, r)| (*k, r.stage.clone())).collect();
        for (id, stage) in late {
            match stage {
                Stage::Collecting => self.show(id, now),
                Stage::Selecting | Stage::Launched(_) => {
                    let k = self.reqs.get(&id).map(|r| r.kind).unwrap_or(ReqKind::Get);
                    self.fail(id, if k == ReqKind::Get { ERR_GET_INTERRUPTED } else { ERR_CREATE_UNKNOWN }, "timed out");
                }
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.reqs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn android(p: &str) -> Source {
        Source::Android { package: p.into(), class: format!("{p}.Svc") }
    }
    fn entry(src: &Source, title: &str) -> Entry {
        Entry {
            view: EntryView { provider: src.key(), title: title.into(), subtitle: String::new(), kind: EntryKind::Credential },
            source: src.clone(),
            intent: Some(Handle(9)),
            rubisco: None,
            option_id: Some("o1".into()),
        }
    }

    #[test]
    fn get_with_two_providers_collects_then_shows_then_launches() {
        let mut c = CredCore::default();
        let (a, b) = (android("a"), android("b"));
        let r = c.begin(ReqKind::Get, "app", vec![a.clone(), b.clone()], 0);
        let fx = c.take_effects();
        assert_eq!(fx.iter().filter(|e| matches!(e, CredEffect::Query { .. })).count(), 2);
        c.provider_done(r, &a, vec![entry(&a, "alice")], 10);
        assert!(c.take_effects().is_empty(), "still waiting for b");
        c.provider_done(r, &b, vec![], 20);
        let fx = c.take_effects();
        let CredEffect::Show { entries, package, .. } = &fx[0] else { panic!("{fx:?}") };
        assert_eq!((entries.len(), package.as_str()), (1, "app"));
        c.select(r, 0, 30);
        let fx = c.take_effects();
        assert!(matches!(&fx[0], CredEffect::Launch { entry, .. } if entry.option_id.as_deref() == Some("o1")));
        c.answered(r);
        let fx = c.take_effects();
        assert!(matches!(fx[0], CredEffect::Hide { .. }) && matches!(fx[1], CredEffect::Succeed { .. }) && matches!(fx[2], CredEffect::Done { .. }));
        assert_eq!(c.active(), 0);
    }

    #[test]
    fn no_provider_or_no_entry_is_an_error_of_the_right_kind() {
        let mut c = CredCore::default();
        c.begin(ReqKind::Get, "app", vec![], 0);
        assert!(c.take_effects().iter().any(|e| matches!(e, CredEffect::Fail { error_type, .. } if error_type == ERR_GET_NO_CREDENTIAL)));
        let a = android("a");
        let r = c.begin(ReqKind::Create, "app", vec![a.clone()], 0);
        c.take_effects();
        c.provider_done(r, &a, vec![], 1);
        assert!(c.take_effects().iter().any(|e| matches!(e, CredEffect::Fail { error_type, .. } if error_type == ERR_CREATE_NO_OPTIONS)));
        assert_eq!(c.active(), 0);
    }

    #[test]
    fn slow_providers_do_not_block_and_a_forgotten_selector_ends() {
        let mut c = CredCore::default();
        let (a, b) = (android("a"), android("b"));
        let r = c.begin(ReqKind::Get, "app", vec![a.clone(), b.clone()], 0);
        c.take_effects();
        c.provider_done(r, &a, vec![entry(&a, "x")], 100);
        c.tick(4999);
        assert!(c.take_effects().is_empty());
        c.tick(5000);
        assert!(matches!(c.take_effects()[0], CredEffect::Show { .. }));
        // b answers after the list was shown: ignored
        c.provider_done(r, &b, vec![entry(&b, "late")], 5001);
        assert!(c.take_effects().is_empty());
        c.tick(5000 + 5 * 60_000);
        assert!(c.take_effects().iter().any(|e| matches!(e, CredEffect::Fail { error_type, .. } if error_type == ERR_GET_INTERRUPTED)));
    }

    #[test]
    fn user_cancel_app_cancel_and_provider_failure() {
        let mut c = CredCore::default();
        let a = android("a");
        let r = c.begin(ReqKind::Get, "app", vec![a.clone()], 0);
        c.take_effects();
        c.provider_done(r, &a, vec![entry(&a, "x")], 1);
        c.take_effects();
        c.dismissed(r);
        assert!(c.take_effects().iter().any(|e| matches!(e, CredEffect::Fail { error_type, .. } if error_type == ERR_GET_USER_CANCELED)));
        let r = c.begin(ReqKind::Create, "app", vec![a.clone()], 0);
        c.take_effects();
        c.cancelled(r);
        let fx = c.take_effects();
        assert!(fx.iter().all(|e| !matches!(e, CredEffect::Fail { .. } | CredEffect::Succeed { .. })));
        assert!(fx.iter().any(|e| matches!(e, CredEffect::Done { .. })));
        let r = c.begin(ReqKind::Get, "app", vec![a.clone()], 0);
        c.take_effects();
        c.provider_failed(r, &a, 1);
        assert!(c.take_effects().iter().any(|e| matches!(e, CredEffect::Fail { error_type, .. } if error_type == ERR_GET_NO_CREDENTIAL)));
        // a launched entry whose activity was cancelled by the user
        let r = c.begin(ReqKind::Get, "app", vec![a.clone()], 0);
        c.take_effects();
        c.provider_done(r, &a, vec![entry(&a, "x")], 1);
        c.select(r, 0, 2);
        c.take_effects();
        c.launch_failed(r, true, "back");
        assert!(c.take_effects().iter().any(|e| matches!(e, CredEffect::Fail { error_type, .. } if error_type == ERR_GET_USER_CANCELED)));
    }

    #[test]
    fn rubisco_entries_are_filled_not_launched() {
        let mut c = CredCore::default();
        let r = c.begin(ReqKind::Get, "app", vec![Source::Rubisco], 0);
        c.take_effects();
        let e = Entry { view: EntryView { provider: "rubisco".into(), title: "alice".into(), subtitle: "".into(), kind: EntryKind::Credential }, source: Source::Rubisco, intent: None, rubisco: Some(("secretservice".into(), "item/1".into())), option_id: None };
        c.provider_done(r, &Source::Rubisco, vec![e], 1);
        c.take_effects();
        c.select(r, 0, 2);
        assert!(matches!(&c.take_effects()[0], CredEffect::RubiscoFill { provider, handle, .. } if provider == "secretservice" && handle == "item/1"));
        // an out-of-range pick and a second pick are ignored
        c.select(r, 5, 3);
        c.select(r, 0, 3);
        assert!(c.take_effects().is_empty());
    }
}
