//! The seams: what the service needs from the rest of the system (all with fakes in the tests).

use rbautofill::core::{SavePrompt, SuggestionSet};
use rbautofill::model::Handle;
use rbbinder::SpIBinder;

use crate::assist::StructureHeader;

/// One installed `AutofillService` (`AutofillServiceInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceEntry {
    pub package: String,
    pub class: String,
    pub label: String,
    /// `android:settingsActivity` of the `<autofill-service>` meta-data.
    pub settings_activity: Option<String>,
}

/// What the package manager knows about a service component.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceCheck {
    pub exists: bool,
    pub enabled: bool,
    /// `android:permission` of the `<service>`: must be `android.permission.BIND_AUTOFILL_SERVICE`.
    pub permission: Option<String>,
}

pub const PERM_BIND_AUTOFILL_SERVICE: &str = "android.permission.BIND_AUTOFILL_SERVICE";
pub const PERM_BIND_CREDENTIAL_PROVIDER: &str = "android.permission.BIND_CREDENTIAL_PROVIDER_SERVICE";

/// Package-manager questions.
pub trait PackageEnv: Send + Sync {
    /// `PackageManagerInternal.getPackageUid`: the app uid of `package` (user 0), if installed.
    fn package_uid(&self, package: &str) -> Option<i32>;
    fn service_check(&self, package: &str, class: &str) -> ServiceCheck;
    fn app_label(&self, package: &str) -> Option<String>;
    /// Installed apps declaring `android.service.autofill.AutofillService` (permission-checked: only valid ones).
    fn autofill_services(&self) -> Vec<ServiceEntry>;
    /// Installed apps declaring `android.service.credentials.CredentialProviderService`.
    fn credential_services(&self) -> Vec<ServiceEntry>;
    /// Services of system apps declaring `android.service.credentials.system.CredentialProviderService` (`CredentialProviderService.SYSTEM_SERVICE_INTERFACE`):
    /// the platform asks them for every request without the user enabling them (microG's `GoogleIdService`, "Sign in with Google").
    fn credential_system_services(&self) -> Vec<ServiceEntry> {
        Vec::new()
    }
}

/// `ActivityTaskManagerInternal.requestAutofillData`: asks the activity for its structure; `done` gets the channel header when the
/// app reports (or `None` after the timeout / when the app is gone).
pub trait AssistRequester: Send + Sync {
    fn request(&self, activity_token: &SpIBinder, flags: i32, done: Box<dyn FnOnce(Option<StructureHeader>) + Send>);
}

/// Binds a service of an app as the system (`RemoteFillService`'s `bindServiceAsUser`).
pub trait ServiceBinder: Send + Sync {
    /// `action` is the intent action the service filters for (`android.service.autofill.AutofillService`).
    fn bind(&self, user: i32, package: &str, class: &str, action: &str, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>);
    fn unbind(&self, user: i32, package: &str, class: &str);
}

/// The shell's side of the autofill UI: the keyboard's suggestion strip or a dialog, and the save prompt.
pub trait ShellAutofill: Send + Sync {
    fn show_suggestions(&self, set: &SuggestionSet);
    fn hide_suggestions(&self, session: i32, set_id: u64);
    fn prompt_save(&self, p: &SavePrompt);
    /// The session is gone: forget what is shown for it.
    fn session_ended(&self, _session: i32) {}
}

/// No shell: nothing is shown (the VM tests answer through `AutofillSvc::suggestion_chosen` themselves).
pub struct NoShell;
impl ShellAutofill for NoShell {
    fn show_suggestions(&self, _set: &SuggestionSet) {}
    fn hide_suggestions(&self, _session: i32, _set_id: u64) {}
    fn prompt_save(&self, _p: &SavePrompt) {}
}

/// Persistent small state (`/data/system/rb-autofill/...`).
pub trait StateStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: Option<&str>);
}

#[derive(Default)]
pub struct MemStore(pub std::sync::Mutex<std::collections::HashMap<String, String>>);
impl StateStore for MemStore {
    fn get(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).cloned()
    }
    fn set(&self, key: &str, value: Option<&str>) {
        let mut m = self.0.lock().unwrap();
        match value {
            Some(v) => {
                m.insert(key.to_string(), v.to_string());
            }
            None => {
                m.remove(key);
            }
        }
    }
}

/// `Handle` of nothing.
pub const NO_HANDLE: Handle = Handle(0);
