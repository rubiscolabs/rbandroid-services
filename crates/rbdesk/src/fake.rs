//! Directory-driven stand-ins of the desktop for rigs that have no compositor and no session bus (the VM, the stage-8 suite): the
//! clipboard "Linux side" and the Linux launcher are plain directories a test driver reads and writes.
//!
//! * [`DirLinuxSide`] (`RB_CLIP_FAKE_DIR=DIR`): what Android publishes appears as `DIR/out/<type with / as _>` (+ `DIR/out/token`); a
//!   Linux copy is played by writing files into `DIR/in/` (named like the types) and then bumping the number in `DIR/in/seq`.
//! * [`DirLauncher`] (`RB_LINUX_LAUNCH_DIR=DIR`): every launch of a Linux handler becomes `DIR/<n>.launch` (`key=value` lines).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::clip::{Bridge, LinuxOffer, LinuxSide, Offer};
use crate::linux::{Handler, LaunchError, LaunchRequest, LinuxLauncher};

fn file_name(mime: &str) -> String {
    mime.replace('/', "_")
}

fn mime_of(name: &str) -> String {
    name.replacen('_', "/", 1)
}

pub struct DirLinuxSide {
    dir: PathBuf,
}

impl DirLinuxSide {
    /// Creates the directories and (when `bridge` is given later through the `OnceLock`) polls `in/seq` for Linux copies.
    pub fn start(dir: &Path, bridge: Arc<OnceLock<Arc<Bridge>>>) -> Arc<DirLinuxSide> {
        let _ = std::fs::create_dir_all(dir.join("out"));
        let _ = std::fs::create_dir_all(dir.join("in"));
        let me = Arc::new(DirLinuxSide { dir: dir.to_path_buf() });
        let d = me.dir.clone();
        std::thread::Builder::new()
            .name("rbdesk-clipdir".into())
            .spawn(move || {
                let mut last = std::fs::read_to_string(d.join("in/seq")).unwrap_or_default();
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    let now = std::fs::read_to_string(d.join("in/seq")).unwrap_or_default();
                    if now == last {
                        continue;
                    }
                    last = now.clone();
                    // a copy on Linux replaces the selection, as a compositor does: what Android published is gone
                    let _ = std::fs::remove_dir_all(d.join("out"));
                    let _ = std::fs::create_dir_all(d.join("out"));
                    let Some(b) = bridge.get() else { continue };
                    let Ok(n) = now.trim().parse::<u64>() else { continue };
                    let mimes: Vec<String> = std::fs::read_dir(d.join("in")).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n != "seq" && n != "own").map(|n| mime_of(&n)).collect()).unwrap_or_default();
                    let own = d.join("in/own").exists();
                    b.linux_changed(if mimes.is_empty() { None } else { Some(LinuxOffer { oid: n, mimes, own }) });
                }
            })
            .ok();
        me
    }
}

impl LinuxSide for DirLinuxSide {
    fn publish(&self, token: u64, offers: Vec<Offer>, primary: bool) {
        let out = self.dir.join("out");
        let _ = std::fs::remove_dir_all(&out);
        let _ = std::fs::create_dir_all(&out);
        for o in offers {
            if let Some(b) = (o.data)() {
                let _ = std::fs::write(out.join(file_name(&o.mime)), b);
            }
        }
        let _ = std::fs::write(out.join("token"), format!("{token}{}", if primary { " primary" } else { "" }));
    }

    fn clear(&self) {
        let out = self.dir.join("out");
        let _ = std::fs::remove_dir_all(&out);
        let _ = std::fs::create_dir_all(&out);
    }

    fn read(&self, _offer: u64, mime: &str, max: usize, _t: Duration) -> Result<Vec<u8>, String> {
        let b = std::fs::read(self.dir.join("in").join(file_name(mime))).map_err(|e| e.to_string())?;
        if b.len() > max { Err("too big".into()) } else { Ok(b) }
    }
}

#[derive(Default)]
pub struct DirLauncher {
    dir: PathBuf,
    n: AtomicU64,
    pub fail: Mutex<Option<String>>,
}

impl DirLauncher {
    pub fn new(dir: &Path) -> DirLauncher {
        let _ = std::fs::create_dir_all(dir);
        DirLauncher { dir: dir.to_path_buf(), n: AtomicU64::new(0), fail: Mutex::new(None) }
    }
}

impl LinuxLauncher for DirLauncher {
    fn launch(&self, h: &Handler, req: &LaunchRequest) -> Result<(), LaunchError> {
        if let Some(f) = self.fail.lock().unwrap().clone() {
            return Err(LaunchError::Failed(f));
        }
        let n = self.n.fetch_add(1, Ordering::SeqCst) + 1;
        let esc = |s: &str| s.replace('\n', "\\n");
        let mut t = format!("handler={}\nname={}\n", h.id, esc(&h.name));
        for u in &req.uris {
            t.push_str(&format!("uri={}\n", esc(u)));
        }
        if let Some(m) = &req.mime {
            t.push_str(&format!("mime={m}\n"));
        }
        if let Some(x) = &req.text {
            t.push_str(&format!("text={}\n", esc(x)));
        }
        if let Some(x) = &req.subject {
            t.push_str(&format!("subject={}\n", esc(x)));
        }
        let tmp = self.dir.join(format!(".{n}.tmp"));
        std::fs::write(&tmp, t).map_err(|e| LaunchError::Failed(e.to_string()))?;
        std::fs::rename(tmp, self.dir.join(format!("{n}.launch"))).map_err(|e| LaunchError::Failed(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{AndroidSide, Clip, Config, FakeSides, NoContent, NoFiles};

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbdesk-fake-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_clipboard_directory_is_both_directions() {
        let d = tmp("clip");
        let slot: Arc<OnceLock<Arc<Bridge>>> = Arc::new(OnceLock::new());
        let side = DirLinuxSide::start(&d, slot.clone());
        let fake = Arc::new(FakeSides::default());
        let b = Arc::new(Bridge::start(Config::default(), side, fake.clone() as Arc<dyn AndroidSide>, Arc::new(NoFiles), Arc::new(NoContent)));
        let _ = slot.set(b.clone());
        b.android_changed(Some(Clip::text("l", "from android")));
        b.flush();
        assert_eq!(std::fs::read(d.join("out/text_plain")).unwrap(), b"from android");
        assert!(d.join("out/text_plain;charset=utf-8").exists());
        std::fs::write(d.join("in/text_plain"), "from linux").unwrap();
        std::fs::write(d.join("in/seq"), "1").unwrap();
        for _ in 0..50 {
            if !fake.android_clips.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fake.android_clips.lock().unwrap()[0].items[0].text.as_deref(), Some("from linux"));
        assert!(!d.join("out/text_plain").exists(), "the Linux copy replaced the selection");
        b.android_changed(Some(Clip::text("l", "again")));
        b.flush();
        assert_eq!(std::fs::read(d.join("out/text_plain")).unwrap(), b"again");
        b.android_changed(None);
        b.flush();
        assert!(!d.join("out/text_plain").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn launches_are_recorded() {
        let d = tmp("launch");
        let l = DirLauncher::new(&d);
        let h = crate::linux::portal_handler();
        l.launch(&h, &LaunchRequest { uris: vec!["https://x.org/".into()], mime: Some("text/html".into()), ..Default::default() }).unwrap();
        let t = std::fs::read_to_string(d.join("1.launch")).unwrap();
        assert!(t.contains("handler=xdg-open") && t.contains("uri=https://x.org/") && t.contains("mime=text/html"), "{t}");
        *l.fail.lock().unwrap() = Some("no".into());
        assert!(l.launch(&h, &LaunchRequest::default()).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
