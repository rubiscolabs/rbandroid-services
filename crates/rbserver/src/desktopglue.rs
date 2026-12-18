//! `.desktop` entries of the apps for a HOST desktop (`--desktop-dir`, desktop windows): GNOME's dash and alt-tab match a window to
//! `<app id>.desktop` and take the name and the icon from it. The window's app id is `android.<package>` (rbwayland's own), so the files are
//! `android.<package>.desktop` with `Name=` the launcher label, `Icon=` the extracted icon and `StartupWMClass=android.<package>`
//! (`rbshell::desktop::DesktopEntryWriter`, the writer the phone's shell uses with the `waydroid.` prefix). They are written into a directory
//! of the run (`DIR/applications`, `DIR/icons`); `tools/host/rbandroid-show.sh --desktop-entries` mirrors them into the host's
//! `~/.local/share/applications` while it runs and removes them again when it ends. Nothing is written outside `DIR` by rbserver.

use std::path::PathBuf;
use std::sync::Arc;

use rbshell::desktop::DesktopEntryWriter;
use rbshell::{ExecStyle, ShellConfig};

use crate::pmglue::Pkgs;

/// The writer for `dir`: entries in `dir/applications`, icons in `dir/icons`, app ids `android.<package>`.
pub fn writer(dir: &str) -> Arc<DesktopEntryWriter> {
    let d = PathBuf::from(dir);
    let cfg = ShellConfig { applications_dir: d.join("applications"), icons_dir: d.join("icons"), host_icons_dir: None, app_id_prefix: "android.".into(), exec_style: ExecStyle::RbandroidCompat, ..ShellConfig::default() };
    Arc::new(DesktopEntryWriter::new(&cfg))
}

/// Writes the entries of every installed app, off the boot path (it reads every launcher APK).
pub fn sync_in_background(w: Arc<DesktopEntryWriter>, pkgs: &Arc<Pkgs>) {
    let pkgs = pkgs.clone();
    let _ = std::thread::Builder::new().name("rbdesktop-entries".into()).spawn(move || {
        let t = std::time::Instant::now();
        let apks = pkgs.installed_apks();
        let r = w.sync_all(&apks);
        eprintln!("rbserver: desktop entries: {} written, {} without launcher, {} removed, {} failed ({:.1}s)", r.written.len(), r.no_launcher.len(), r.removed.len(), r.failed.len(), t.elapsed().as_secs_f32());
    });
}
