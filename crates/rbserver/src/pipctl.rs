//! `--pip-ctl FILE`: the test and tool hook for the picture-in-picture window. Lines appended to FILE are the controls the shell's PiP
//! window has (`docs/core/rbshell.md` "Picture-in-picture"), performed in process:
//!
//! ```text
//! pip expand            *expand* (the activity returns to full screen)
//! pip close             *close* (the activity finishes)
//! pip action N          the N-th RemoteAction (`4294967295` = the app's own close action)
//! pip stash 0|1         stash / unstash the window (`onPictureInPictureUiStateChanged`)
//! pip move X Y [W H]    the user moved (and resized) the window: new bounds in display pixels
//! pip request           the system asks the top activity of the focused task to enter PiP (`requestPictureInPictureMode`)
//! pip hide              the shell hides the focused task's window (the user went home): what auto-enter reacts to
//! pip status            prints `pipctl: status task=T bounds=[..] actions=N`
//! ```
//!
//! Every line prints its result as `rbserver: pipctl: ...` (the stage-8 driver and the show tool read it).

use std::path::PathBuf;

use rbsvc_task::TaskService;

pub fn watch(path: PathBuf, task: TaskService) {
    std::thread::Builder::new()
        .name("pip-ctl".into())
        .spawn(move || {
            // the file lives in the persistent /data of a test run: what an earlier run appended is history, not a command
            let mut seen = std::fs::read_to_string(&path).map(|t| t.lines().count()).unwrap_or(0);
            loop {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    let lines: Vec<&str> = text.lines().collect();
                    for l in lines.iter().skip(seen) {
                        line(&task, l.trim());
                    }
                    seen = lines.len();
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        })
        .ok();
}

/// One command (public for the tests).
pub fn line(task: &TaskService, l: &str) -> String {
    let w: Vec<&str> = l.split_whitespace().collect();
    let out = match w.as_slice() {
        ["pip", rest @ ..] => run(task, rest),
        [] => return String::new(),
        _ => format!("unknown command {l:?}"),
    };
    eprintln!("rbserver: pipctl: {out}");
    out
}

fn run(task: &TaskService, w: &[&str]) -> String {
    if let ["hide"] = w {
        return match task.with_core(|c| c.focused_task()) {
            Some(t) => format!("hide task {t} -> {}", task.set_task_visible(t, false)),
            None => "hide: no focused task".into(),
        };
    }
    let Some(pinned) = task.pinned_task() else {
        return match w {
            ["request"] => {
                // no PiP window yet: the focused task's top activity is asked
                let t = task.with_core(|c| c.focused_task());
                match t {
                    Some(t) => format!("request task {t} -> {}", task.request_picture_in_picture_mode(t)),
                    None => "request: no focused task".into(),
                }
            }
            _ => "no picture-in-picture window".into(),
        };
    };
    match w {
        ["expand"] => format!("expand task {pinned} -> {}", task.pip_expand(pinned)),
        ["close"] => format!("close task {pinned} -> {}", task.pip_close(pinned)),
        ["action", n] => match n.parse::<u32>() {
            Ok(i) => format!("action {i} task {pinned} -> {}", task.pip_invoke_action(pinned, i)),
            Err(_) => format!("bad action index {n:?}"),
        },
        ["stash", v] => format!("stash {v} task {pinned} -> {}", task.pip_set_stashed(pinned, *v == "1")),
        ["move", rest @ ..] => {
            let n: Vec<i32> = rest.iter().filter_map(|x| x.parse().ok()).collect();
            let Some(cur) = task.pip_window(pinned) else { return "no window".into() };
            let (cw, ch) = (cur.bounds[2] - cur.bounds[0], cur.bounds[3] - cur.bounds[1]);
            let (x, y, w, h) = match n[..] {
                [x, y] => (x, y, cw, ch),
                [x, y, w, h] => (x, y, w, h),
                _ => return format!("usage: pip move X Y [W H]"),
            };
            format!("move task {pinned} to ({x},{y}) {w}x{h} -> {}", task.pip_set_bounds(pinned, [x, y, x + w, y + h]))
        }
        ["request"] => format!("request: already in picture-in-picture (task {pinned})"),
        ["status"] => match task.pip_window(pinned) {
            Some(p) => format!("status task={pinned} bounds={:?} actions={} aspect={:.3} stashed={}", p.bounds, p.actions.len(), p.aspect, p.stashed),
            None => "status: none".into(),
        },
        other => format!("unknown pip command {other:?}"),
    }
}
