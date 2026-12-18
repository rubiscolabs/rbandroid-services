//! [`ShellBridge`]: the production implementation of every shell-facing seam of `rbserver`, over the session D-Bus.
//!
//! ```text
//!  rbsvc-window  ShellHost ---------+                       +--> com.rubisco.Shell.Display   (orientation, immersive hints)
//!  rbsvc-task    ShellTasks --------+--> ShellBridge --Bus-->+--> Wayland toplevel table      (for rbwayland)
//!  rbsvc-notify  ShellSink ---------+    (one I/O thread)    +--> org.freedesktop.Notifications + com.rubisco.Shell.Notifications
//!  rbsvc-ime     ShellKeyboard ------+                       +--> com.rubisco.Shell.Keyboard
//!  rbsvc-pm      ShellPrompt --------+                       +--> com.rubisco.Shell.Prompt     (NEW)
//!  rbsvc-perm    PermissionPrompt ---+                       +--> com.rubisco.Shell.Privacy
//!  rbserver      StatusBarHost, screen requests --------------+--> com.rubisco.Shell.StatusBar / .Screen (NEW)
//!   <-- the shell: signals + calls to the name com.rubisco.Android we own (Ime, Prompt objects) -- and the input socket
//! ```
//! Wiring is two steps because the cores need the bridge to be built and the bridge needs the cores to answer:
//! `ShellBridge::connect(config)` first, then `attach_*` once the services exist (see `docs/core/rbshell.md`).

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbabi_intent::ComponentName;
use rbbinder::SpIBinder;
use rbime::{IcResult, ImeToken, InputToken, RequestId, ShowHideReason, TrackerToken};
use rbnotify::{Alert, RankingUpdate, ShellNotification, ToastShow};
use rbpm::host::ConfirmationRequest;
use rbsvc_ime::{ImeSvc, ShellKeyboard, StartInput};
use rbsvc_notify::ShellSink;
use rbsvc_perm::traits::PermissionPrompt;
use rbsvc_pm::traits::{BroadcastSink, ShellPrompt};
use rbsvc_task::ShellTasks;
use rbshell_api::{PowerAction, ShellHost, StatusBarHost};
use rbwm::{DisplayId, Effect};

use crate::config::ShellConfig;
use crate::core::{CoreAnswers, ImeCore, NotifyShellClient, PromptCore};
use crate::dbus::{Bus, BusConfig, NAME_FLAG_DO_NOT_QUEUE};
use crate::desktop::{DesktopEntryWriter, DesktopSync};
use crate::input::{InputServer, InputSink};
use crate::keyboard::KeyboardBridge;
use crate::labels::{AppLabels, EntryLabels};
use crate::notify::NotifyBridge;
use crate::privacy::{PrivacyBridge, PrivacySource};
use crate::prompt::PromptBridge;
use crate::statusbar::{PowerActions, ScreenRequest, StatusBarBridge};
use crate::windows::{Toplevel, ToplevelEvent, WindowBridge};

pub struct ShellBridge {
    cfg: Arc<ShellConfig>,
    bus: Bus,
    windows: Arc<WindowBridge>,
    notify: Arc<NotifyBridge>,
    keyboard: Arc<KeyboardBridge>,
    prompt: Arc<PromptBridge>,
    vpn: Arc<crate::vpn::VpnBridge>,
    privacy: Arc<PrivacyBridge>,
    statusbar: Arc<StatusBarBridge>,
    insets: Arc<crate::insets::InsetsBridge>,
    autofill: Arc<crate::autofill::AutofillBridge>,
    registry: Arc<crate::credproviders::Registry>,
    desktop: Arc<DesktopEntryWriter>,
    input: Mutex<Option<InputServer>>,
}

impl ShellBridge {
    /// Starts the bridge: the bus connection comes up in the background (and again after every loss), so this never
    /// fails and never waits for the shell. Labels come from the desktop entries this crate writes.
    pub fn connect(config: ShellConfig) -> Arc<ShellBridge> {
        let labels: Arc<dyn AppLabels> = Arc::new(EntryLabels::new(&config));
        Self::connect_with(config, labels)
    }

    pub fn connect_with(config: ShellConfig, labels: Arc<dyn AppLabels>) -> Arc<ShellBridge> {
        let cfg = Arc::new(config);
        let bus = Bus::connect(BusConfig { call_timeout: cfg.call_timeout, label: "rbshell".into(), ..BusConfig { address: cfg.bus_address.clone(), ..Default::default() } });
        let windows = Arc::new(WindowBridge::new(cfg.clone(), bus.downgrade(), labels.clone()));
        let notify = NotifyBridge::start(cfg.clone(), &bus, labels.clone());
        let keyboard = KeyboardBridge::start(cfg.clone(), &bus);
        let vpn = crate::vpn::VpnBridge::start(cfg.clone(), &bus);
        let autofill = crate::autofill::AutofillBridge::start(cfg.clone(), &bus, labels.clone());
        let registry = crate::credproviders::Registry::start(cfg.clone(), &bus);
        autofill.set_registry(registry.clone());
        let prompt = PromptBridge::start(cfg.clone(), &bus, labels);
        let privacy = PrivacyBridge::start(cfg.clone(), &bus);
        let statusbar = Arc::new(StatusBarBridge::new(cfg.clone(), bus.downgrade()));
        let insets = crate::insets::InsetsBridge::start(cfg.clone(), &bus);
        {
            // the shell (re)appeared: it holds none of the display hints and status-bar state we set
            let w = Arc::downgrade(&windows);
            let sb = Arc::downgrade(&statusbar);
            bus.watch_name(&cfg.shell_name, move |owner| {
                if owner.is_none() {
                    return;
                }
                if let Some(w) = w.upgrade() {
                    w.resync();
                }
                if let Some(sb) = sb.upgrade() {
                    sb.resync();
                }
            });
        }
        // the name the shell calls (text, prompt answers); a second instance must not steal it
        {
            let own = cfg.own_name.clone();
            bus.request_name(&own, NAME_FLAG_DO_NOT_QUEUE);
        }
        let desktop = Arc::new(DesktopEntryWriter::new(&cfg));
        Arc::new(ShellBridge { cfg, bus, windows, notify, keyboard, prompt, vpn, privacy, statusbar, insets, autofill, registry, desktop, input: Mutex::new(None) })
    }

    /// The autofill UI (suggestions in the keyboard strip, save prompt) as the `ShellAutofill` of `rbsvc-autofill`.
    pub fn autofill(&self) -> Arc<crate::autofill::AutofillBridge> {
        self.autofill.clone()
    }

    /// [`ShellBridge::autofill`] as the seam of the autofill service.
    pub fn autofill_shell(&self) -> Arc<dyn rbsvc_autofill::traits::ShellAutofill> {
        Arc::new(crate::autofill::AutofillShell(self.autofill.clone()))
    }

    /// The credential selector as the seam of the credential service.
    pub fn credential_shell(&self) -> Arc<dyn rbsvc_autofill::credential::ShellCredentials> {
        Arc::new(crate::autofill::CredentialShell(self.autofill.clone()))
    }

    /// The Rubisco credential providers (`com.rubisco.Autofill`).
    pub fn credential_providers(&self) -> Arc<crate::credproviders::Registry> {
        self.registry.clone()
    }

    pub fn config(&self) -> &ShellConfig {
        &self.cfg
    }

    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    pub fn wait_connected(&self, timeout: Duration) -> bool {
        self.bus.wait_connected(timeout)
    }

    // ---- wiring --------------------------------------------------------------------------------------

    /// Who is told the device's safe area, the phone's rotation and the transient bars (`com.rubisco.Shell.Insets`, 5.8); what the
    /// shell said before is delivered at once.
    pub fn attach_insets(&self, sink: Arc<dyn crate::insets::InsetsSink>) {
        self.insets.set_sink(sink);
    }

    /// The input method service (`Arc<ImeSvc>` or a fake): the keyboard answers into it.
    pub fn attach_ime(&self, ime: Arc<dyn ImeCore>) {
        self.keyboard.set_core(ime);
    }

    /// `NotifyServer::shell_binder()` (or the `com.rubisco.notification_shell` binder of another process).
    pub fn attach_notifications(&self, shell_binder: SpIBinder) {
        self.notify.set_core(NotifyShellClient::new(shell_binder));
    }

    /// Where prompt answers go ([`CoreAnswers`] over the real services).
    pub fn attach_answers(&self, answers: Arc<dyn PromptCore>) {
        self.prompt.set_core(answers);
    }

    /// Serves `com.rubisco.Android.Vpn` over `control` (`rbvpn::VpnManager`) and returns what the manager tells the shell
    /// through (`VpnManager::set_events`).
    pub fn attach_vpn(&self, control: Arc<dyn rbshell_api::vpn::VpnControl>) -> Arc<dyn rbshell_api::vpn::VpnEvents> {
        self.vpn.attach(control);
        self.vpn.set_statusbar(self.statusbar.clone());
        self.vpn.clone()
    }

    pub fn set_privacy_source(&self, s: Arc<dyn PrivacySource>) {
        self.privacy.set_source(s);
    }

    /// Re-read the privacy source now (an AppOps event).
    pub fn privacy_changed(&self) {
        self.privacy.poke();
    }

    /// What the status bar's `shutdown` / `reboot` / `restart` do (`rbshell::device::Logind`); without it they are logged only.
    pub fn attach_power(&self, power: Arc<dyn PowerActions>) {
        self.statusbar.set_power(power);
    }

    /// Asks the shell to put the screen on, dim or off (`com.rubisco.Shell.Screen.RequestState`; best effort: the shell owns the
    /// screen and may decline, and nothing happens while it is away).
    pub fn request_screen(&self, state: ScreenRequest) {
        self.statusbar.request_screen(state);
    }

    /// Serves `com.rubisco.Android.Apps` (`Launch`, `StartComponent`, `Close`, `SetRotation`): what `rbam` calls over
    /// D-Bus. `control` is rbserver's own ([`crate::rbam::TaskAppControl`]).
    pub fn export_apps(&self, control: Arc<dyn crate::rbam::AppControl>) {
        self.bus.export(crate::rbam::APPS_PATH, Arc::new(crate::rbam::AppsObject::new(control)));
    }

    /// Serves `com.rubisco.Android.Pip` (`Expand`, `Close`, `InvokeAction`, `SetBounds`, `SetStashed`): the controls of the picture-in-picture
    /// window, called by the shell (docs/core/rbshell.md "Picture-in-picture").
    pub fn export_pip(&self, task: rbsvc_task::TaskService) {
        let obj = crate::pip::PipObject::new(self.cfg.clone(), self.bus.downgrade(), self.windows.clone(), task);
        self.bus.export(crate::pip::PIP_PATH, Arc::new(obj));
    }

    /// The task whose picture-in-picture window has this app id (the `.pip` id or the plain one).
    pub fn windows_pip_task(&self, app_id: &str) -> Option<i32> {
        self.windows.pip_task_of(app_id)
    }

    // ---- the app grid ---------------------------------------------------------------------------------

    pub fn desktop(&self) -> Arc<DesktopEntryWriter> {
        self.desktop.clone()
    }

    /// Decorates the package manager's `BroadcastSink` so installs and removals keep the grid current.
    pub fn desktop_sync(&self, inner: Arc<dyn BroadcastSink>, apk_of: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> Arc<DesktopSync> {
        Arc::new(DesktopSync::new(inner, self.desktop.clone(), apk_of))
    }

    // ---- windows for rbwayland -------------------------------------------------------------------------

    pub fn toplevels(&self) -> Vec<Toplevel> {
        self.windows.toplevels()
    }
    pub fn toplevel(&self, task: i32) -> Option<Toplevel> {
        self.windows.toplevel(task)
    }
    pub fn subscribe_toplevels(&self) -> Receiver<ToplevelEvent> {
        self.windows.subscribe()
    }

    // ---- prompts ---------------------------------------------------------------------------------------

    /// A VPN app wants the user's consent (rbnet's `Effect::RequestVpnConsent`).
    pub fn request_vpn_consent(&self, package: &str, user_id: i32) {
        self.prompt.request_vpn_consent(package, user_id);
    }
    pub fn pending_prompts(&self) -> Vec<(u64, String)> {
        self.prompt.pending()
    }
    pub fn cancel_permission_request(&self, request_id: u64) {
        self.prompt.cancel_permission_request(request_id);
    }

    // ---- input -------------------------------------------------------------------------------------------

    /// Serves the compositor's input stream on `config.input_socket` (an error if it is not set).
    pub fn serve_input(&self, sink: Arc<dyn InputSink>) -> std::io::Result<()> {
        let path = self.cfg.input_socket.clone().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "ShellConfig::input_socket is not set"))?;
        *self.input.lock().unwrap() = Some(InputServer::start(&path, sink, None)?);
        Ok(())
    }

    pub fn input_socket(&self) -> Option<PathBuf> {
        self.input.lock().unwrap().as_ref().map(|s| s.path().to_path_buf())
    }

    /// Test / diagnostics hooks.
    pub fn notifications(&self) -> &Arc<NotifyBridge> {
        &self.notify
    }
    pub fn prompts(&self) -> &Arc<PromptBridge> {
        &self.prompt
    }

    /// Stops the threads, clears the privacy report, closes the bus.
    pub fn shutdown(&self) {
        self.privacy.clear();
        self.notify.stop();
        if let Some(i) = self.input.lock().unwrap().take() {
            i.stop();
        }
        self.bus.close();
    }
}

impl Drop for ShellBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `ImeSvc` as the keyboard's core, for `attach_ime(svc.clone())`.
pub fn ime_core(svc: &Arc<ImeSvc>) -> Arc<dyn ImeCore> {
    svc.clone()
}

/// `CoreAnswers` as the prompts' core.
pub fn answers(a: CoreAnswers) -> Arc<dyn PromptCore> {
    Arc::new(a)
}

// =============================================================================================
// The seams
// =============================================================================================

impl ShellHost for ShellBridge {
    fn on_effect(&self, effect: &Effect) {
        self.windows.on_effect(effect)
    }
    fn freeze_rotation(&self, display: DisplayId, rotation: i32) {
        self.windows.freeze_rotation(display, rotation)
    }
    fn thaw_rotation(&self, display: DisplayId) {
        self.windows.thaw_rotation(display)
    }
    fn is_rotation_frozen(&self, display: DisplayId) -> bool {
        self.windows.is_rotation_frozen(display)
    }
}

impl ShellTasks for ShellBridge {
    fn task_created(&self, task: i32, real_activity: Option<&ComponentName>, affinity: Option<&str>, resizeable: bool, user_id: i32) {
        self.windows.task_created(task, real_activity, affinity, resizeable, user_id)
    }
    fn task_removed(&self, task: i32) {
        self.windows.task_removed(task)
    }
    fn task_to_front(&self, task: i32) {
        self.windows.task_to_front(task)
    }
    fn task_to_back(&self, task: i32) {
        self.windows.task_to_back(task)
    }
    fn task_changed(&self, task: i32) {
        self.windows.task_changed(task)
    }
    fn recents_changed(&self) {
        self.windows.recents_changed()
    }
    fn task_label_changed(&self, task: i32, label: Option<&str>) {
        self.windows.task_label_changed(task, label)
    }
    fn pip_changed(&self, task: i32, pip: Option<&rbshell_api::PipWindow>) {
        self.windows.pip_changed(task, pip)
    }
}

impl ShellSink for ShellBridge {
    fn connected(&self, ranking: &RankingUpdate) {
        self.notify.connected(ranking)
    }
    fn posted(&self, n: &Arc<ShellNotification>, ranking: &RankingUpdate) {
        self.notify.posted(n, ranking)
    }
    fn removed(&self, n: &Arc<ShellNotification>, ranking: &RankingUpdate, reason: i32) {
        self.notify.removed(n, ranking, reason)
    }
    fn ranking_update(&self, ranking: &RankingUpdate) {
        self.notify.ranking_update(ranking)
    }
    fn alert(&self, a: &Alert) {
        self.notify.alert(a)
    }
    fn clear_alert(&self, key: &str) {
        self.notify.clear_alert(key)
    }
    fn toast_show(&self, t: &ToastShow) {
        self.notify.toast_show(t)
    }
    fn toast_hide(&self, package: &str, token: u64) {
        self.notify.toast_hide(package, token)
    }
    fn developer_warning(&self, uid: i32, text: &str) {
        self.notify.developer_warning(uid, text)
    }
}

impl ShellKeyboard for ShellBridge {
    fn bind(&self, token: ImeToken, method_id: &str, display: DisplayId) {
        self.keyboard.bind(token, method_id, display)
    }
    fn unbind(&self, token: ImeToken) {
        self.keyboard.unbind(token)
    }
    fn start_input(&self, input: &StartInput) {
        self.keyboard.start_input(input)
    }
    fn unbind_input(&self) {
        self.keyboard.unbind_input()
    }
    fn finish_input(&self, input_token: Option<InputToken>) {
        self.keyboard.finish_input(input_token)
    }
    fn show(&self, reason: ShowHideReason, tracker: Option<TrackerToken>) {
        self.keyboard.show(reason, tracker)
    }
    fn hide(&self, reason: ShowHideReason, tracker: Option<TrackerToken>) {
        self.keyboard.hide(reason, tracker)
    }
    fn input_connection_result(&self, request: RequestId, result: &IcResult) {
        self.keyboard.input_connection_result(request, result)
    }
}

impl ShellPrompt for ShellBridge {
    fn request_user_confirmation(&self, req: &ConfirmationRequest) {
        self.prompt.request_user_confirmation(req)
    }
    fn cancel_user_confirmation(&self, session_id: i32) {
        ShellPrompt::cancel_user_confirmation(&*self.prompt, session_id)
    }
}

/// `IStatusBarService`'s effects: panels, disable flags, icons, IME switcher, nav-bar mode, toasts, ambient display and the
/// power actions (see [`crate::statusbar`]; the shell objects they go to are NEW, `docs/core/rbshell.md` section 5.7).
impl StatusBarHost for ShellBridge {
    fn collapse_panels(&self) {
        self.statusbar.collapse_panels()
    }
    fn expand_notifications_panel(&self) {
        self.statusbar.expand_notifications_panel()
    }
    fn expand_settings_panel(&self, sub_panel: Option<&str>) {
        self.statusbar.expand_settings_panel(sub_panel)
    }
    fn toggle_panel(&self) {
        self.statusbar.toggle_panel()
    }
    fn disable_flags(&self, disable1: i32, disable2: i32) {
        self.statusbar.disable_flags(disable1, disable2)
    }
    fn set_icon(&self, slot: &str, visible: bool) {
        self.statusbar.set_icon(slot, visible)
    }
    fn ime_window_status(&self, display_id: i32, vis: i32, back_disposition: i32, show_ime_switcher: bool) {
        self.statusbar.ime_window_status(display_id, vis, back_disposition, show_ime_switcher)
    }
    fn panel_revealed(&self, clear_notification_effects: bool, num_items: i32) {
        self.statusbar.panel_revealed(clear_notification_effects, num_items)
    }
    fn panel_hidden(&self) {
        self.statusbar.panel_hidden()
    }
    fn clear_notification_effects(&self) {
        self.statusbar.clear_notification_effects()
    }
    fn power_action(&self, action: PowerAction) {
        self.statusbar.power_action(action)
    }
    fn pinning_toast(&self, entering: Option<bool>) {
        self.statusbar.pinning_toast(entering)
    }
    fn suppress_ambient_display(&self, suppress: bool) {
        self.statusbar.suppress_ambient_display(suppress)
    }
    fn nav_bar_mode(&self, mode: i32) {
        self.statusbar.nav_bar_mode(mode)
    }
}

/// Push for the privacy indicator: register the bridge with `PermService::add_active_ops_observer` and an op of a
/// sensor (camera, microphone, location) starting or finishing re-reads the privacy source at once, so `privacy_poll`
/// can be long (it stays as the safety net and the lease renewal). Other ops are ignored.
impl rbsvc_perm::ActiveOpsObserver for ShellBridge {
    fn op_active_changed(&self, op: i32, _uid: i32, _package: &str, _attribution_tag: Option<&str>, _active: bool) {
        if crate::privacy::sensor_of_op(op).is_some() {
            self.privacy_changed();
        }
    }
}

/// The network system's consent dialog is the shell's: `net_system.set_vpn_consent_prompt(bridge.clone())`, and
/// `CoreAnswers { vpn: Some(net_system), .. }` brings the answer back.
impl rbsvc_net::VpnConsentPrompt for ShellBridge {
    fn request_vpn_consent(&self, package: &str, user_id: i32) {
        ShellBridge::request_vpn_consent(self, package, user_id)
    }
    fn request_vpn_scope_consent(&self, package: &str, user_id: i32) {
        self.prompt.request_vpn_scope_consent(package, user_id);
    }
}

impl PermissionPrompt for ShellBridge {
    fn request_permissions(&self, request_id: u64, package: &str, user_id: i32, permissions: &[String]) {
        self.prompt.request_permissions(request_id, package, user_id, permissions)
    }
}

/// Delivers every `ShellTasks` call to two receivers, in order. `rbserver`'s `WmGlue` is *also* the window manager's
/// task bookkeeping (`set_task`, `focus_task`, `remove_task`), so the bridge cannot replace it: it joins it
/// (`TasksTee { first: wmglue, second: bridge }`).
pub struct TasksTee {
    pub first: Arc<dyn ShellTasks>,
    pub second: Arc<dyn ShellTasks>,
}

impl ShellTasks for TasksTee {
    fn task_created(&self, task: i32, real_activity: Option<&ComponentName>, affinity: Option<&str>, resizeable: bool, user_id: i32) {
        self.first.task_created(task, real_activity, affinity, resizeable, user_id);
        self.second.task_created(task, real_activity, affinity, resizeable, user_id);
    }
    fn task_removed(&self, task: i32) {
        self.first.task_removed(task);
        self.second.task_removed(task);
    }
    fn task_to_front(&self, task: i32) {
        self.first.task_to_front(task);
        self.second.task_to_front(task);
    }
    fn task_to_back(&self, task: i32) {
        self.first.task_to_back(task);
        self.second.task_to_back(task);
    }
    fn task_changed(&self, task: i32) {
        self.first.task_changed(task);
        self.second.task_changed(task);
    }
    fn recents_changed(&self) {
        self.first.recents_changed();
        self.second.recents_changed();
    }
    fn task_label_changed(&self, task: i32, label: Option<&str>) {
        self.first.task_label_changed(task, label);
        self.second.task_label_changed(task, label);
    }
    fn pip_changed(&self, task: i32, pip: Option<&rbshell_api::PipWindow>) {
        self.first.pip_changed(task, pip);
        self.second.pip_changed(task, pip);
    }
}
