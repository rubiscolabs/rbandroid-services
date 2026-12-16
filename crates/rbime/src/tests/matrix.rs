//! The soft input mode matrix: what `ImeVisibilityStateComputer.computeState` decides when a window
//! gains IME focus. The expected values below were derived by hand from the Java source (each row
//! names the branch), not by running the port.

use std::cell::RefCell;
use std::rc::Rc;

use super::harness::*;
use crate::*;

use ShowHideReason as R;
use soft_input::*;

const F: i32 = IS_FORWARD_NAVIGATION;
const RESIZE: i32 = ADJUST_RESIZE;

#[derive(Clone)]
struct Row {
    name: &'static str,
    mode: i32,
    editor: bool,
    focus_changed: bool,
    by_gain: bool,
    allow: bool,
    shown: bool,
    req_vis: bool,
    restore: bool,
    large: bool,
    hide_cfg: bool,
    win_flags: i32,
    last_requested: Option<bool>,
    expect: Option<(bool, ShowHideReason)>,
}

fn row(name: &'static str, mode: i32, expect: Option<(bool, ShowHideReason)>) -> Row {
    Row {
        name,
        mode,
        editor: true,
        focus_changed: true,
        by_gain: true,
        allow: true,
        shown: false,
        req_vis: false,
        restore: false,
        large: false,
        hide_cfg: true,
        win_flags: 0,
        last_requested: None,
        expect,
    }
}

impl Row {
    fn no_editor(mut self) -> Row {
        self.editor = false;
        self
    }
    fn same_window(mut self) -> Row {
        self.focus_changed = false;
        self
    }
    fn not_by_gain(mut self) -> Row {
        self.by_gain = false;
        self
    }
    fn deny(mut self) -> Row {
        self.allow = false;
        self
    }
    fn shown(mut self) -> Row {
        self.shown = true;
        self
    }
    fn req_vis(mut self) -> Row {
        self.req_vis = true;
        self
    }
    fn restore(mut self) -> Row {
        self.restore = true;
        self
    }
    fn large(mut self) -> Row {
        self.large = true;
        self
    }
    fn no_hide_cfg(mut self) -> Row {
        self.hide_cfg = false;
        self
    }
    fn flags(mut self, f: i32) -> Row {
        self.win_flags = f;
        self
    }
    fn last(mut self, v: bool) -> Row {
        self.last_requested = Some(v);
        self
    }
}

fn run(r: &Row) -> (Option<ImeVisibilityResult>, bool) {
    let env = Rc::new(RefCell::new(EnvState::default()));
    if r.restore {
        env.borrow_mut().restore.insert(w(1));
    }
    let fake = FakeEnv(env);
    let mut comp = ImeVisibilityStateComputer::new();
    if let Some(last) = r.last_requested {
        // a previous IME target (window 0) with a known requested visibility
        comp.set_window_state(Some(w(0)), ImeTargetWindowState::new(0, 0, true, true, true, 0));
        comp.request_ime_visibility(Some(w(0)), last);
        comp.last_ime_target_window = Some(w(0));
    }
    comp.input_shown = r.shown;
    comp.set_window_state(
        Some(w(1)),
        ImeTargetWindowState::new(r.mode, r.win_flags, r.focus_changed, r.editor, r.by_gain, 0),
    );
    let ctx = ComputeContext { env: &fake, large_screen: r.large, hide_ime_when_no_editor_focus: r.hide_cfg };
    let res = comp.compute_state(Some(w(1)), r.allow, r.req_vis, &ctx);
    (res, comp.is_requested_ime_visible(Some(w(1))))
}

fn show(r: ShowHideReason) -> Option<(bool, ShowHideReason)> {
    Some((true, r))
}
fn hide(r: ShowHideReason) -> Option<(bool, ShowHideReason)> {
    Some((false, r))
}

fn rows() -> Vec<Row> {
    let nf = window_flags::FLAG_NOT_FOCUSABLE;
    let alt = window_flags::FLAG_ALT_FOCUSABLE_IM;
    vec![
        // ---- STATE_UNSPECIFIED ----
        row("U: no editor, new window -> hide unspecified", STATE_UNSPECIFIED, hide(R::HideUnspecifiedWindow)).no_editor(),
        row("U: no editor, NOT_FOCUSABLE window, nothing shown -> no opinion", STATE_UNSPECIFIED, None).no_editor().flags(nf),
        row("U: no editor, ALT_FOCUSABLE_IM window, nothing shown -> no opinion", STATE_UNSPECIFIED, None).no_editor().flags(alt),
        row(
            "U: no editor, NOT_FOCUSABLE, shown -> hide (window gained focus without editor)",
            STATE_UNSPECIFIED,
            hide(R::HideWindowGainedFocusWithoutEditor),
        )
        .no_editor()
        .flags(nf)
        .shown(),
        row(
            "U: no editor, NOT_FOCUSABLE, app already requested the IME -> hide",
            STATE_UNSPECIFIED,
            hide(R::HideWindowGainedFocusWithoutEditor),
        )
        .no_editor()
        .flags(nf)
        .req_vis(),
        row("U: no editor, NOT_FOCUSABLE, shown, but not started by window focus -> no opinion", STATE_UNSPECIFIED, None)
            .no_editor()
            .flags(nf)
            .shown()
            .not_by_gain(),
        row("U: no editor, NOT_FOCUSABLE, shown, DeviceConfig off -> no opinion", STATE_UNSPECIFIED, None)
            .no_editor()
            .flags(nf)
            .shown()
            .no_hide_cfg(),
        row("U|resize|fwd, editor -> auto show", STATE_UNSPECIFIED | RESIZE | F, show(R::ShowAutoEditorForwardNav)),
        row("U|fwd, editor, phone (no resize) -> no opinion", STATE_UNSPECIFIED | F, None),
        row("U|fwd, editor, large screen -> auto show", STATE_UNSPECIFIED | F, show(R::ShowAutoEditorForwardNav)).large(),
        row("U|resize, editor, not forward -> no opinion", STATE_UNSPECIFIED | RESIZE, None),
        row("U|pan|fwd, editor -> no opinion", STATE_UNSPECIFIED | ADJUST_PAN | F, None),
        row("U|nothing|fwd, editor -> no opinion", STATE_UNSPECIFIED | ADJUST_NOTHING | F, None),
        row("U|resize|fwd, no editor -> hide unspecified (first branch wins)", STATE_UNSPECIFIED | RESIZE | F, hide(R::HideUnspecifiedWindow))
            .no_editor(),
        row(
            "U, editor, same window refocused by window focus -> hide (R compat)",
            STATE_UNSPECIFIED,
            hide(R::HideSameWindowFocusedWithoutEditor),
        )
        .same_window(),
        row("U, editor, same window, not by window focus -> no opinion", STATE_UNSPECIFIED, None).same_window().not_by_gain(),
        row(
            "U|resize|fwd, editor, same window by focus -> auto show wins over the compat hide",
            STATE_UNSPECIFIED | RESIZE | F,
            show(R::ShowAutoEditorForwardNav),
        )
        .same_window(),
        // ---- STATE_UNCHANGED ----
        row("UNCHANGED, editor -> no opinion", STATE_UNCHANGED, None),
        row("UNCHANGED, editor, previous target wanted the IME -> inherits", STATE_UNCHANGED, None).last(true),
        row("UNCHANGED, no editor, nothing shown -> no opinion", STATE_UNCHANGED, None).no_editor(),
        row("UNCHANGED, no editor, IME shown -> hide", STATE_UNCHANGED, hide(R::HideWindowGainedFocusWithoutEditor)).no_editor().shown(),
        row("UNCHANGED, editor, same window by focus -> hide (R compat)", STATE_UNCHANGED, hide(R::HideSameWindowFocusedWithoutEditor)).same_window(),
        // ---- STATE_HIDDEN ----
        row("HIDDEN|fwd, editor -> no opinion", STATE_HIDDEN | F, None),
        row("HIDDEN, no editor, shown -> hide", STATE_HIDDEN, hide(R::HideWindowGainedFocusWithoutEditor)).no_editor().shown(),
        row("HIDDEN|fwd, editor, restorable -> NOT restored (app hides on purpose)", STATE_HIDDEN | F, None).restore(),
        row("HIDDEN (backward), editor, restorable -> restored", STATE_HIDDEN, show(R::ShowRestoreImeVisibility)).restore(),
        // ---- STATE_ALWAYS_HIDDEN ----
        row("ALWAYS_HIDDEN|fwd, editor -> no opinion", STATE_ALWAYS_HIDDEN | F, None),
        row("ALWAYS_HIDDEN, editor, restorable -> never restored", STATE_ALWAYS_HIDDEN, None).restore(),
        row("ALWAYS_HIDDEN, no editor, shown -> hide", STATE_ALWAYS_HIDDEN, hide(R::HideWindowGainedFocusWithoutEditor)).no_editor().shown(),
        // ---- STATE_VISIBLE ----
        row("VISIBLE|fwd, editor, allowed -> show", STATE_VISIBLE | F, show(R::ShowStateVisibleForwardNav)),
        row("VISIBLE|fwd, editor, not allowed -> ignored", STATE_VISIBLE | F, None).deny(),
        row("VISIBLE, editor, backward -> no opinion", STATE_VISIBLE, None),
        row("VISIBLE|fwd, no editor, allowed (old target sdk) -> show", STATE_VISIBLE | F, show(R::ShowStateVisibleForwardNav)).no_editor(),
        row("VISIBLE|fwd, no editor, not allowed, nothing shown -> no opinion", STATE_VISIBLE | F, None).no_editor().deny(),
        row(
            "VISIBLE|fwd, no editor, not allowed, shown -> hide (no editor)",
            STATE_VISIBLE | F,
            hide(R::HideWindowGainedFocusWithoutEditor),
        )
        .no_editor()
        .deny()
        .shown(),
        // ---- STATE_ALWAYS_VISIBLE ----
        row("ALWAYS_VISIBLE, editor, allowed, new window -> show", STATE_ALWAYS_VISIBLE, show(R::ShowStateAlwaysVisible)),
        row("ALWAYS_VISIBLE|fwd, editor, allowed -> show", STATE_ALWAYS_VISIBLE | F, show(R::ShowStateAlwaysVisible)),
        row(
            "ALWAYS_VISIBLE, editor, allowed, same window -> only the compat hide",
            STATE_ALWAYS_VISIBLE,
            hide(R::HideSameWindowFocusedWithoutEditor),
        )
        .same_window(),
        row("ALWAYS_VISIBLE, editor, not allowed -> ignored", STATE_ALWAYS_VISIBLE, None).deny(),
        row("ALWAYS_VISIBLE, no editor, allowed -> show", STATE_ALWAYS_VISIBLE, show(R::ShowStateAlwaysVisible)).no_editor(),
        // ---- restoring a previous IME visibility ----
        row("U, editor, restorable -> restore", STATE_UNSPECIFIED, show(R::ShowRestoreImeVisibility)).restore(),
        row("UNCHANGED, editor, restorable -> restore", STATE_UNCHANGED, show(R::ShowRestoreImeVisibility)).restore(),
        row("VISIBLE|fwd, editor, restorable -> restore comes first", STATE_VISIBLE | F, show(R::ShowRestoreImeVisibility)).restore(),
        row("ALWAYS_VISIBLE, editor, restorable -> restore comes first", STATE_ALWAYS_VISIBLE, show(R::ShowRestoreImeVisibility)).restore(),
        row("U, NO editor, restorable -> needs an editor, falls to hide", STATE_UNSPECIFIED, hide(R::HideUnspecifiedWindow))
            .no_editor()
            .restore(),
        row("U, editor, same window, restorable -> restore", STATE_UNSPECIFIED, show(R::ShowRestoreImeVisibility)).restore().same_window(),
    ]
}

#[test]
fn compute_state_matrix() {
    let mut failures = Vec::new();
    for r in rows() {
        let (res, _) = run(&r);
        let got = res.map(|x| (x.visible, x.reason));
        if got != r.expect {
            failures.push(format!("{}: expected {:?}, got {:?}", r.name, r.expect, got));
        }
    }
    assert!(failures.is_empty(), "{} rows differ:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_matrix_has_dozens_of_rows() {
    assert!(rows().len() >= 40);
}

#[test]
fn state_unchanged_inherits_the_requested_visibility_of_the_last_target() {
    let r = row("", STATE_UNCHANGED, None).last(true);
    assert!(run(&r).1);
    let r = row("", STATE_UNCHANGED, None).last(false);
    assert!(!run(&r).1);
    // a window without a previous target starts "not requested"
    let r = row("", STATE_UNCHANGED, None);
    assert!(!run(&r).1);
}

#[test]
fn restore_and_hide_results_update_the_requested_visibility() {
    assert!(run(&row("", STATE_UNSPECIFIED, None).restore()).1, "restore marks the window as requesting the IME");
    let (_, requested) = run(&row("", STATE_UNSPECIFIED, None).no_editor().flags(window_flags::FLAG_NOT_FOCUSABLE).shown());
    assert!(!requested, "WindowGainedFocusWithoutEditor clears the request");
}

// ---- the same decisions end to end through startInputOrWindowGainedFocus --------------------------

fn e2e(mode: i32) -> Vec<(u64, bool)> {
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100).mode(mode));
    T::vis_calls(&t.fx())
}

#[test]
fn soft_input_mode_end_to_end() {
    let table: Vec<(&str, i32, Vec<(u64, bool)>)> = vec![
        ("unspecified", STATE_UNSPECIFIED, vec![]),
        ("unspecified resize", STATE_UNSPECIFIED | RESIZE, vec![]),
        ("unspecified resize fwd", STATE_UNSPECIFIED | RESIZE | F, vec![(1, true)]),
        ("unspecified pan fwd", STATE_UNSPECIFIED | ADJUST_PAN | F, vec![]),
        ("unchanged", STATE_UNCHANGED, vec![]),
        ("hidden fwd", STATE_HIDDEN | F, vec![]),
        ("always hidden fwd", STATE_ALWAYS_HIDDEN | F, vec![]),
        ("visible", STATE_VISIBLE, vec![]),
        ("visible fwd", STATE_VISIBLE | F, vec![(1, true)]),
        ("always visible", STATE_ALWAYS_VISIBLE, vec![(1, true)]),
    ];
    for (name, mode, expect) in table {
        assert_eq!(e2e(mode), expect, "{name}");
    }
}

#[test]
fn visible_mode_shows_the_keyboard_once_the_app_asks() {
    // computeState says "show": the client is told; its InsetsController then requests the IME inset
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100).mode(STATE_ALWAYS_VISIBLE));
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, true)]);
    t.connect_ime();
    // the requested visibility arrives from rbwm (updateRequestedVisibleTypes)
    assert!(!t.svc.is_input_shown(0), "nothing is shown until the app's requested visible types arrive");
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    assert!(t.svc.is_input_shown(0));
}

#[test]
fn switching_to_a_window_without_editor_hides_an_ime_that_is_up() {
    // computeState: window without editor gains focus while the IME is shown -> hide
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    t.start(Start::new(1, 200).mode(STATE_UNCHANGED).no_editor().window_flags(window_flags::FLAG_NOT_FOCUSABLE));
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, false)]);
}

#[test]
fn ime_requested_visible_of_the_client_counts_as_shown() {
    // computeState(.., imeRequestedVisible): the window already asked for the IME inset
    let mut t = T::new();
    t.client(1);
    t.start(
        Start::new(1, 100)
            .mode(STATE_UNCHANGED)
            .no_editor()
            .window_flags(window_flags::FLAG_NOT_FOCUSABLE)
            .requested_visible(true),
    );
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, false)]);
}

#[test]
fn restore_visibility_through_a_new_start() {
    let mut t = T::new();
    t.client(1);
    t.env.borrow_mut().restore.insert(w(100));
    let r = t.start(Start::new(1, 100));
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, true)]);
    assert!(t.svc.focused_soft_input_mode(0).is_some());
}
