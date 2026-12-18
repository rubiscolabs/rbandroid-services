//! Configuration of the bridge.

use std::path::PathBuf;
use std::time::Duration;

/// What the generated `.desktop` entries run (`Exec=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecStyle {
    /// `rbandroid launch <pkg>`: what the shell recognises today (`isAndroidEntry`: the `Exec` starts with
    /// `rbandroid launch `), so **no shell change**. `rbandroid` is `rbam` under its compatibility name
    /// (`rbam` behaves as the Python `rbandroid` when `argv[0]` is `rbandroid`).
    RbandroidCompat,
    /// `rbam start <pkg>`: our own name. The shell's `isAndroidEntry` then has to accept it (one line of Dart).
    Rbam,
}

#[derive(Debug, Clone)]
pub struct ShellConfig {
    /// A D-Bus address; `None` = `DBUS_SESSION_BUS_ADDRESS`.
    pub bus_address: Option<String>,
    /// The shell's well-known name.
    pub shell_name: String,
    /// The notification server's name.
    pub notifications_name: String,
    /// The name this crate owns (so the shell can tell the bridge is there and call it).
    pub own_name: String,
    /// The app id prefix of an Android app's window, `<prefix><package>`: the shell, the compositor and the
    /// notification icons key on it. `waydroid.` is what the shell and `rbcomposite` hard-code today, so keeping it
    /// is again the no-shell-change choice; `android.` is the name the new system would pick once they are renamed.
    pub app_id_prefix: String,
    /// `~/.local/share/applications`.
    pub applications_dir: PathBuf,
    /// Where extracted launcher icons go (as this process sees the path).
    pub icons_dir: PathBuf,
    /// The same directory as the *shell* sees it, for the `Icon=` line, when rbserver runs in a mount namespace
    /// (the Android root) where the bind-mounted directory has another path. `None`: the same.
    pub host_icons_dir: Option<PathBuf>,
    pub exec_style: ExecStyle,
    /// Locale for labels read from APKs (BCP 47; `None` = from `LANG`, else `en`).
    pub locale: Option<String>,
    /// Only believe signals / calls that come from the current owner of the shell's / the notification server's name.
    pub verify_sender: bool,
    /// How often the privacy source is polled.
    pub privacy_poll: Duration,
    /// How often an unchanged non-empty privacy report is repeated (the shell's lease is 25 s).
    pub privacy_renew: Duration,
    /// Forward `RequestOrientation` as `SetWindowHints(orientation)`.
    pub forward_orientation: bool,
    /// Forward hidden system bars as `SetWindowHints(immersive)`.
    pub forward_immersive: bool,
    /// Timeout of a call to the shell.
    pub call_timeout: Duration,
    /// How long a `Keyboard.ShowForApp` counts as "on its way" (the shell's `Inset` has not said the keyboard is up yet): a `startInput` for
    /// another layout in that time moves the request along; later, a keyboard that is not up is never asked for by a `startInput`.
    pub keyboard_show_pending: Duration,
    /// The shell answers `ShowForApp` "ignored" while the app's window is not focused yet (it may be a moment behind the service): the ask is repeated at
    /// this interval until the keyboard is up or `keyboard_show_pending` is over (zero: never repeated).
    pub keyboard_show_retry: Duration,
    /// A call from the shell's keyboard (`CommitText`, `GetSurroundingText`...) that arrives before the field's `startInput` has reached us (the shell's
    /// keyboard comes up a moment before the editor is connected: the first key of a field was lost, the surrounding text answered "no active input") waits
    /// up to this long for the input instead of failing (zero: fails at once).
    pub keyboard_input_wait: Duration,
    /// Where the compositor's input stream connects (None: not served).
    pub input_socket: Option<PathBuf>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root"));
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        ShellConfig {
            bus_address: None,
            shell_name: crate::proto::SHELL_NAME.into(),
            notifications_name: crate::proto::FDO_NOTIFICATIONS_NAME.into(),
            own_name: crate::proto::OWN_NAME.into(),
            app_id_prefix: "waydroid.".into(),
            applications_dir: data.join("applications"),
            icons_dir: data.join("rubisco-android/icons"),
            host_icons_dir: None,
            exec_style: ExecStyle::RbandroidCompat,
            locale: None,
            verify_sender: true,
            privacy_poll: Duration::from_secs(2),
            privacy_renew: Duration::from_secs(10),
            forward_orientation: true,
            forward_immersive: true,
            call_timeout: Duration::from_secs(5),
            keyboard_show_pending: Duration::from_secs(3),
            keyboard_show_retry: Duration::from_millis(500),
            keyboard_input_wait: Duration::from_millis(1500),
            input_socket: None,
        }
    }
}

impl ShellConfig {
    /// `${XDG_RUNTIME_DIR}/rubisco/input.sock`, the conventional place of the compositor's input stream.
    pub fn default_input_socket() -> Option<PathBuf> {
        std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("rubisco/android-input.sock"))
    }

    pub fn app_id_of(&self, package: &str) -> String {
        format!("{}{}", self.app_id_prefix, package)
    }

    /// The package of an app id of ours (`None` for any other app).
    pub fn package_of_app_id<'a>(&self, app_id: &'a str) -> Option<&'a str> {
        app_id.strip_prefix(self.app_id_prefix.as_str()).filter(|p| !p.is_empty())
    }

    pub fn locale_tag(&self) -> String {
        if let Some(l) = &self.locale {
            return l.clone();
        }
        let lang = std::env::var("LC_ALL").ok().filter(|s| !s.is_empty()).or_else(|| std::env::var("LANG").ok()).unwrap_or_default();
        let tag = lang.split(['.', '@']).next().unwrap_or("");
        if tag.len() >= 2 && tag != "C" && tag != "POSIX" { tag.to_string() } else { "en".to_string() }
    }
}
