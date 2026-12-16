//! `com.rubisco.ImeShellBridge`: how the Rubisco shell (Flutter/Dart, another process) is the keyboard.
//!
//! Hand-written, AIDL-less binder protocol, two interfaces:
//!
//! * `com.rubisco.IImeShell` (this service; the shell calls it): [`tx`] codes. Arguments are plain parcel
//!   primitives (`long` = int64, `String` = String16, `boolean` = int32). Every call is synchronous and replies
//!   with the AIDL header (`int 0`) then a result: an `int` status ([`status`]: `0` = OK) or, where noted, a
//!   `boolean`. Editor operations take the `inputToken` of the `startInput` callback they belong to.
//! * `com.rubisco.IImeShellCallback` (the shell implements it and passes it to `connect`): [`cb`] codes, all
//!   `oneway`: one transaction per [`rbime::ImeEffect`] (and per shell-UI effect), in the order the service
//!   produced them. The `request` id of `input_connection_result` is the **tag** the shell gave the request.
//!
//! The same messages could be carried over a unix socket later: [`ShellMsg`] is the message, `write`/`read` its
//! parcel form (a length-prefixed frame of that parcel is the socket form). Documented in `docs/svc/ime.md`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{DeathRecipient, PResult, Parcel, Remotable, SpIBinder, FLAG_ONEWAY};
use rbime::*;

use crate::traits::ShellKeyboard;
use crate::wire::*;
use crate::ImeSvc;

pub const DESCRIPTOR: &str = "com.rubisco.IImeShell";
pub const CALLBACK_DESCRIPTOR: &str = "com.rubisco.IImeShellCallback";
/// The service name in the servicemanager.
pub const SERVICE_NAME: &str = "com.rubisco.ImeShellBridge";

/// Result codes of the `int`-returning calls.
pub mod status {
    pub const OK: i32 = 0;
    /// `InvalidImeToken`: the keyboard instance is stale (a newer binding exists).
    pub const INVALID_IME_TOKEN: i32 = 1;
    /// `StaleInput`: that input (editor) ended; nothing was sent.
    pub const STALE_INPUT: i32 = 2;
    /// `NoActiveInput`: the editor has no connection.
    pub const NO_ACTIVE_INPUT: i32 = 3;
    /// Any other refusal (`IllegalArgument`, ...).
    pub const REFUSED: i32 = 4;
}

/// Transactions of `IImeShell` (shell -> service).
pub mod tx {
    /// `connect(IBinder callback)`: the shell attaches; replaces a previous shell.
    pub const CONNECT: u32 = 1;
    /// `disconnect()`.
    pub const DISCONNECT: u32 = 2;
    /// `boolean ime_connected(long token)` (answer to `bind`).
    pub const IME_CONNECTED: u32 = 10;
    /// `boolean ime_disconnected(long token)`.
    pub const IME_DISCONNECTED: u32 = 11;
    /// `boolean ime_binding_died(long token)`.
    pub const IME_BINDING_DIED: u32 = 12;
    /// `int ime_window_visible(long token, int heightPx)`: the keyboard is on screen (drives the IME inset).
    pub const IME_WINDOW_VISIBLE: u32 = 13;
    /// `int ime_window_hidden(long token)`.
    pub const IME_WINDOW_HIDDEN: u32 = 14;
    /// `int ime_set_window_status(long token, int vis, int backDisposition)`.
    pub const IME_SET_WINDOW_STATUS: u32 = 15;
    /// `int ime_report_start_input(long token, long inputToken)`.
    pub const IME_REPORT_START_INPUT: u32 = 16;
    /// `int ime_report_fullscreen_mode(long token, boolean)`.
    pub const IME_REPORT_FULLSCREEN_MODE: u32 = 17;
    /// `int ime_show_my_soft_input(long token)`.
    pub const IME_SHOW_MY_SOFT_INPUT: u32 = 18;
    /// `int ime_hide_my_soft_input(long token)`.
    pub const IME_HIDE_MY_SOFT_INPUT: u32 = 19;
    /// `int ime_set_input_method(long token, String id, int subtypeHash)` (`0` = no subtype).
    pub const IME_SET_INPUT_METHOD: u32 = 20;
    /// `boolean ime_switch_to_next_input_method(long token, boolean onlyCurrentIme)`.
    pub const IME_SWITCH_TO_NEXT: u32 = 21;
    /// `boolean ime_switch_to_previous_input_method(long token)`.
    pub const IME_SWITCH_TO_PREVIOUS: u32 = 22;
    /// `boolean ime_should_offer_switching_to_next_input_method(long token)`.
    pub const IME_SHOULD_OFFER_SWITCHING: u32 = 23;
    /// `int ime_switch_button_click(long token, int displayId)`.
    pub const IME_SWITCH_BUTTON_CLICK: u32 = 24;
    /// `int ime_notify_user_action(long token)`.
    pub const IME_NOTIFY_USER_ACTION: u32 = 25;
    /// `int ime_send_ime_back_result(long callbackId, int resultCode)`: `ResultReceiver.send` of `start_input`'s `imeBack`.
    pub const IME_SEND_BACK_RESULT: u32 = 26;

    // ---- editor operations (first argument: the inputToken of start_input) ----
    /// `int ime_commit_text(long input, String text, int newCursorPosition)`.
    pub const COMMIT_TEXT: u32 = 30;
    /// `int ime_set_composing_text(long input, String text, int newCursorPosition)`.
    pub const SET_COMPOSING_TEXT: u32 = 31;
    /// `int ime_finish_composing_text(long input)`.
    pub const FINISH_COMPOSING_TEXT: u32 = 32;
    /// `int ime_delete_surrounding_text(long input, int before, int after)`.
    pub const DELETE_SURROUNDING_TEXT: u32 = 33;
    /// `int ime_delete_surrounding_text_in_code_points(long input, int before, int after)`.
    pub const DELETE_SURROUNDING_TEXT_IN_CODE_POINTS: u32 = 34;
    /// `int ime_send_key_event(long input, int action, int keyCode, int metaState)`.
    pub const SEND_KEY_EVENT: u32 = 35;
    /// `int ime_perform_editor_action(long input, int actionCode)`.
    pub const PERFORM_EDITOR_ACTION: u32 = 36;
    /// `int ime_set_selection(long input, int start, int end)`.
    pub const SET_SELECTION: u32 = 37;
    /// `int ime_begin_batch_edit(long input)`.
    pub const BEGIN_BATCH_EDIT: u32 = 38;
    /// `int ime_end_batch_edit(long input)`.
    pub const END_BATCH_EDIT: u32 = 39;
    /// `int ime_get_text_before_cursor(long input, int length, int flags, long tag)`: answer in `input_connection_result(tag)`.
    pub const GET_TEXT_BEFORE_CURSOR: u32 = 40;
    /// `int ime_get_text_after_cursor(long input, int length, int flags, long tag)`.
    pub const GET_TEXT_AFTER_CURSOR: u32 = 41;
    /// `int ime_get_selected_text(long input, int flags, long tag)`.
    pub const GET_SELECTED_TEXT: u32 = 42;
    /// `int ime_get_surrounding_text(long input, int before, int after, int flags, long tag)`.
    pub const GET_SURROUNDING_TEXT: u32 = 43;
    /// `int ime_request_cursor_updates(long input, int mode, int filter /* -1: none */, long tag)`.
    pub const REQUEST_CURSOR_UPDATES: u32 = 44;
    /// `int ime_set_ime_consumes_input(long input, boolean)`.
    pub const SET_IME_CONSUMES_INPUT: u32 = 45;
    /// `int ime_set_composing_region(long input, int start, int end)`.
    pub const SET_COMPOSING_REGION: u32 = 46;
    /// `int ime_get_cursor_caps_mode(long input, int reqModes, long tag)`.
    pub const GET_CURSOR_CAPS_MODE: u32 = 47;
}

/// Transactions of `IImeShellCallback` (service -> shell), all `oneway`.
pub mod cb {
    pub const BIND: u32 = 1;
    pub const UNBIND: u32 = 2;
    pub const INITIALIZE: u32 = 3;
    pub const BIND_INPUT: u32 = 4;
    pub const UNBIND_INPUT: u32 = 5;
    pub const START_INPUT: u32 = 6;
    pub const FINISH_INPUT: u32 = 7;
    pub const SHOW: u32 = 8;
    pub const HIDE: u32 = 9;
    pub const UPDATE_SELECTION: u32 = 10;
    pub const VIEW_CLICKED: u32 = 11;
    pub const UPDATE_CURSOR: u32 = 12;
    pub const UPDATE_CURSOR_ANCHOR_INFO: u32 = 13;
    pub const UPDATE_EXTRACTED_TEXT: u32 = 14;
    pub const DISPLAY_COMPLETIONS: u32 = 15;
    pub const APP_PRIVATE_COMMAND: u32 = 16;
    pub const INVALIDATE_INPUT: u32 = 17;
    pub const REMOVE_IME_SURFACE: u32 = 18;
    pub const SET_SESSION_ENABLED: u32 = 19;
    pub const FINISH_SESSION: u32 = 20;
    pub const CHANGE_SUBTYPE: u32 = 21;
    pub const NAV_BUTTON_FLAGS_CHANGED: u32 = 22;
    pub const INPUT_CONNECTION_RESULT: u32 = 23;
    pub const IME_WINDOW_STATUS: u32 = 24;
    pub const SHOW_PICKER: u32 = 25;
    pub const HIDE_PICKER: u32 = 26;
    pub const INPUT_METHOD_CHANGED: u32 = 27;
    pub const INPUT_METHOD_LIST_UPDATED: u32 = 28;
}

/// One service -> shell message.
#[derive(Debug, Clone, PartialEq)]
pub enum ShellMsg {
    Ime(ImeEffect),
    /// `request` is the shell's tag.
    InputResult { request: RequestId, result: IcResult },
    WindowStatus { display: DisplayId, vis: i32, back_disposition: i32, show_switcher: bool },
    ShowPicker { display: DisplayId, user: UserId, items: Vec<PickerItem>, selected_ime: String, selected_subtype_index: i32 },
    HidePicker { display: DisplayId },
    InputMethodChanged { id: String },
    ListUpdated { user: UserId },
}

fn w_opt_str(p: &mut Parcel, s: Option<&str>) {
    p.write_string16(s);
}

fn write_editor(p: &mut Parcel, e: &EditorInfo) {
    p.write_i32(e.input_type);
    p.write_i32(e.ime_options);
    w_opt_str(p, e.private_ime_options.as_deref());
    w_opt_str(p, e.action_label.as_deref());
    p.write_i32(e.action_id);
    p.write_i32(e.initial_sel_start);
    p.write_i32(e.initial_sel_end);
    p.write_i32(e.initial_caps_mode);
    w_opt_str(p, e.hint_text.as_deref());
    w_opt_str(p, e.label.as_deref());
    w_opt_str(p, Some(&e.package_name));
    p.write_i32(e.field_id);
    w_opt_str(p, e.field_name.as_deref());
    write_string_array(p, e.hint_locales.as_deref());
    write_string_array(p, Some(&e.content_mime_types));
    p.write_i32(e.initial_tool_type);
}

fn read_editor(p: &mut Parcel) -> PResult<EditorInfo> {
    Ok(EditorInfo {
        input_type: p.read_i32()?,
        ime_options: p.read_i32()?,
        private_ime_options: p.read_string16()?,
        action_label: p.read_string16()?,
        action_id: p.read_i32()?,
        initial_sel_start: p.read_i32()?,
        initial_sel_end: p.read_i32()?,
        initial_caps_mode: p.read_i32()?,
        hint_text: p.read_string16()?,
        label: p.read_string16()?,
        package_name: p.read_string16()?.unwrap_or_default(),
        field_id: p.read_i32()?,
        field_name: p.read_string16()?,
        hint_locales: read_string_array(p)?,
        content_mime_types: read_string_array(p)?.unwrap_or_default(),
        target_input_method_user: None,
        initial_tool_type: p.read_i32()?,
    })
}

fn write_subtype_summary(p: &mut Parcel, s: &InputMethodSubtype) {
    p.write_str16(&s.language_tag);
    p.write_str16(&s.locale);
    p.write_str16(&s.mode);
    p.write_str16(&s.extra_value);
    p.write_bool(s.is_auxiliary);
    p.write_bool(s.is_ascii_capable);
    p.write_i32(s.hash_code());
}

fn read_subtype_summary(p: &mut Parcel) -> PResult<InputMethodSubtype> {
    Ok(InputMethodSubtype {
        language_tag: p.read_str16()?,
        locale: p.read_str16()?,
        mode: p.read_str16()?,
        extra_value: p.read_str16()?,
        is_auxiliary: p.read_bool()?,
        is_ascii_capable: p.read_bool()?,
        subtype_id: p.read_i32()?, // the hash the shell must send back in `ime_set_input_method`
        ..Default::default()
    })
}

fn opt_id(v: Option<u64>) -> i64 {
    v.map(|v| v as i64).unwrap_or(0)
}

fn some_id(v: i64) -> Option<u64> {
    if v == 0 { None } else { Some(v as u64) }
}

impl ShellMsg {
    /// The transaction code and the parcel (with interface token) of this message.
    pub fn write(&self) -> (u32, Parcel) {
        let mut p = Parcel::new();
        p.write_interface_token(CALLBACK_DESCRIPTOR);
        let code = match self {
            ShellMsg::Ime(e) => match e {
                ImeEffect::Bind { token, method_id, display } => {
                    p.write_i64(token.0 as i64);
                    p.write_str16(method_id);
                    p.write_i32(*display);
                    cb::BIND
                }
                ImeEffect::Unbind { token } => {
                    p.write_i64(token.0 as i64);
                    cb::UNBIND
                }
                ImeEffect::Initialize { token, display, nav_button_flags } => {
                    p.write_i64(token.0 as i64);
                    p.write_i32(*display);
                    p.write_i32(*nav_button_flags);
                    cb::INITIALIZE
                }
                ImeEffect::BindInput { client_uid, client_pid, fallback_connection } => {
                    p.write_i32(*client_uid);
                    p.write_i32(*client_pid);
                    p.write_i64(fallback_connection.0 as i64);
                    cb::BIND_INPUT
                }
                ImeEffect::UnbindInput => cb::UNBIND_INPUT,
                ImeEffect::StartInput {
                    input_token,
                    connection,
                    editor_info,
                    restarting,
                    nav_button_flags,
                    ime_back_callback,
                    session,
                    client_uid,
                    client_pid,
                    display,
                } => {
                    p.write_i64(input_token.0 as i64);
                    p.write_i64(opt_id(connection.map(|c| c.0)));
                    p.write_bool(*restarting);
                    p.write_i32(*nav_button_flags);
                    p.write_i64(opt_id(*ime_back_callback));
                    p.write_i64(session.0 as i64);
                    p.write_i32(*client_uid);
                    p.write_i32(*client_pid);
                    p.write_i32(*display);
                    write_editor(&mut p, editor_info);
                    cb::START_INPUT
                }
                ImeEffect::FinishInput { input_token } => {
                    p.write_i64(opt_id(input_token.map(|t| t.0)));
                    cb::FINISH_INPUT
                }
                ImeEffect::Show { reason, tracker } => {
                    p.write_i32(*reason as i32);
                    p.write_i64(opt_id(tracker.map(|t| t.0)));
                    cb::SHOW
                }
                ImeEffect::Hide { reason, tracker } => {
                    p.write_i32(*reason as i32);
                    p.write_i64(opt_id(tracker.map(|t| t.0)));
                    cb::HIDE
                }
                ImeEffect::UpdateSelection { old_sel_start, old_sel_end, new_sel_start, new_sel_end, candidates_start, candidates_end } => {
                    for v in [old_sel_start, old_sel_end, new_sel_start, new_sel_end, candidates_start, candidates_end] {
                        p.write_i32(*v);
                    }
                    cb::UPDATE_SELECTION
                }
                ImeEffect::ViewClicked { focus_changed } => {
                    p.write_bool(*focus_changed);
                    cb::VIEW_CLICKED
                }
                ImeEffect::UpdateCursor { rect } => {
                    for v in [rect.left, rect.top, rect.right, rect.bottom] {
                        p.write_i32(v);
                    }
                    cb::UPDATE_CURSOR
                }
                ImeEffect::UpdateCursorAnchorInfo { info } => {
                    p.write_i32(info.selection_start);
                    p.write_i32(info.selection_end);
                    p.write_i32(info.composing_text_start);
                    w_opt_str(&mut p, info.composing_text.as_deref());
                    p.write_f32(info.insertion_marker_horizontal);
                    p.write_f32(info.insertion_marker_top);
                    p.write_f32(info.insertion_marker_baseline);
                    p.write_f32(info.insertion_marker_bottom);
                    p.write_i32(info.insertion_marker_flags);
                    write_f32_array(&mut p, Some(&info.matrix));
                    cb::UPDATE_CURSOR_ANCHOR_INFO
                }
                ImeEffect::UpdateExtractedText { token, text } => {
                    p.write_i32(*token);
                    w_extracted(&mut p, text);
                    cb::UPDATE_EXTRACTED_TEXT
                }
                ImeEffect::DisplayCompletions { completions } => {
                    p.write_i32(completions.len() as i32);
                    for c in completions {
                        p.write_i64(c.id);
                        p.write_i32(c.position);
                        w_opt_str(&mut p, c.text.as_deref());
                        w_opt_str(&mut p, c.label.as_deref());
                    }
                    cb::DISPLAY_COMPLETIONS
                }
                ImeEffect::AppPrivateCommand { action, data } => {
                    p.write_str16(action);
                    p.write_i32(data.len() as i32);
                    for (k, v) in data {
                        p.write_str16(k);
                        p.write_str16(v);
                    }
                    cb::APP_PRIVATE_COMMAND
                }
                ImeEffect::InvalidateInput { editor_info, connection, session_id } => {
                    write_editor(&mut p, editor_info);
                    p.write_i64(connection.0 as i64);
                    p.write_i32(*session_id);
                    cb::INVALIDATE_INPUT
                }
                ImeEffect::RemoveImeSurface => cb::REMOVE_IME_SURFACE,
                ImeEffect::SetSessionEnabled { session, enabled } => {
                    p.write_i64(session.0 as i64);
                    p.write_bool(*enabled);
                    cb::SET_SESSION_ENABLED
                }
                ImeEffect::FinishSession { session } => {
                    p.write_i64(session.0 as i64);
                    cb::FINISH_SESSION
                }
                ImeEffect::ChangeInputMethodSubtype { subtype } => {
                    p.write_bool(subtype.is_some());
                    if let Some(s) = subtype {
                        write_subtype_summary(&mut p, s);
                    }
                    cb::CHANGE_SUBTYPE
                }
                ImeEffect::NavButtonFlagsChanged { flags } => {
                    p.write_i32(*flags);
                    cb::NAV_BUTTON_FLAGS_CHANGED
                }
                ImeEffect::InputConnectionResult { request, result } => {
                    return ShellMsg::InputResult { request: *request, result: result.clone() }.write();
                }
            },
            ShellMsg::InputResult { request, result } => {
                p.write_i64(request.0 as i64);
                match result {
                    Err(IcFailure::TimedOut) => p.write_i32(0),
                    Err(IcFailure::Cancelled) => p.write_i32(1),
                    Err(IcFailure::Remote(m)) => {
                        p.write_i32(2);
                        p.write_str16(m);
                    }
                    Ok(IcReply::Text(t)) => {
                        p.write_i32(10);
                        w_opt_str(&mut p, t.as_deref());
                    }
                    Ok(IcReply::Int(i)) => {
                        p.write_i32(11);
                        p.write_i32(*i);
                    }
                    Ok(IcReply::Bool(b)) => {
                        p.write_i32(12);
                        p.write_bool(*b);
                    }
                    Ok(IcReply::ExtractedText(t)) => {
                        p.write_i32(13);
                        p.write_bool(t.is_some());
                        if let Some(t) = t {
                            w_extracted(&mut p, t);
                        }
                    }
                    Ok(IcReply::SurroundingText(t)) => {
                        p.write_i32(14);
                        p.write_bool(t.is_some());
                        if let Some(t) = t {
                            p.write_str16(&t.text);
                            p.write_i32(t.selection_start);
                            p.write_i32(t.selection_end);
                            p.write_i32(t.offset);
                        }
                    }
                    Ok(IcReply::TextBoundsInfoResult(c)) => {
                        p.write_i32(15);
                        p.write_i32(*c);
                    }
                }
                cb::INPUT_CONNECTION_RESULT
            }
            ShellMsg::WindowStatus { display, vis, back_disposition, show_switcher } => {
                p.write_i32(*display);
                p.write_i32(*vis);
                p.write_i32(*back_disposition);
                p.write_bool(*show_switcher);
                cb::IME_WINDOW_STATUS
            }
            ShellMsg::ShowPicker { display, user, items, selected_ime, selected_subtype_index } => {
                p.write_i32(*display);
                p.write_i32(*user);
                p.write_str16(selected_ime);
                p.write_i32(*selected_subtype_index);
                p.write_i32(items.len() as i32);
                for it in items {
                    p.write_str16(&it.ime_id);
                    p.write_i32(it.subtype_index);
                    p.write_bool(it.subtype.is_some());
                    if let Some(s) = &it.subtype {
                        write_subtype_summary(&mut p, s);
                    }
                }
                cb::SHOW_PICKER
            }
            ShellMsg::HidePicker { display } => {
                p.write_i32(*display);
                cb::HIDE_PICKER
            }
            ShellMsg::InputMethodChanged { id } => {
                p.write_str16(id);
                cb::INPUT_METHOD_CHANGED
            }
            ShellMsg::ListUpdated { user } => {
                p.write_i32(*user);
                cb::INPUT_METHOD_LIST_UPDATED
            }
        };
        (code, p)
    }

    /// Parses a callback transaction (interface token checked).
    pub fn read(code: u32, p: &mut Parcel) -> PResult<ShellMsg> {
        if !p.enforce_interface(CALLBACK_DESCRIPTOR) {
            return Err(PERMISSION_DENIED);
        }
        Ok(match code {
            cb::BIND => ShellMsg::Ime(ImeEffect::Bind {
                token: ImeToken(p.read_i64()? as u64),
                method_id: p.read_str16()?,
                display: p.read_i32()?,
            }),
            cb::UNBIND => ShellMsg::Ime(ImeEffect::Unbind { token: ImeToken(p.read_i64()? as u64) }),
            cb::INITIALIZE => ShellMsg::Ime(ImeEffect::Initialize {
                token: ImeToken(p.read_i64()? as u64),
                display: p.read_i32()?,
                nav_button_flags: p.read_i32()?,
            }),
            cb::BIND_INPUT => ShellMsg::Ime(ImeEffect::BindInput {
                client_uid: p.read_i32()?,
                client_pid: p.read_i32()?,
                fallback_connection: ConnectionId(p.read_i64()? as u64),
            }),
            cb::UNBIND_INPUT => ShellMsg::Ime(ImeEffect::UnbindInput),
            cb::START_INPUT => {
                let input_token = InputToken(p.read_i64()? as u64);
                let connection = some_id(p.read_i64()?).map(ConnectionId);
                let restarting = p.read_bool()?;
                let nav_button_flags = p.read_i32()?;
                let ime_back_callback = some_id(p.read_i64()?);
                let session = SessionId(p.read_i64()? as u64);
                let client_uid = p.read_i32()?;
                let client_pid = p.read_i32()?;
                let display = p.read_i32()?;
                let editor_info = read_editor(p)?;
                ShellMsg::Ime(ImeEffect::StartInput {
                    input_token,
                    connection,
                    editor_info,
                    restarting,
                    nav_button_flags,
                    ime_back_callback,
                    session,
                    client_uid,
                    client_pid,
                    display,
                })
            }
            cb::FINISH_INPUT => ShellMsg::Ime(ImeEffect::FinishInput { input_token: some_id(p.read_i64()?).map(InputToken) }),
            cb::SHOW | cb::HIDE => {
                let reason = reason_from_i32(p.read_i32()?);
                let tracker = some_id(p.read_i64()?).map(TrackerToken);
                ShellMsg::Ime(if code == cb::SHOW { ImeEffect::Show { reason, tracker } } else { ImeEffect::Hide { reason, tracker } })
            }
            cb::UPDATE_SELECTION => ShellMsg::Ime(ImeEffect::UpdateSelection {
                old_sel_start: p.read_i32()?,
                old_sel_end: p.read_i32()?,
                new_sel_start: p.read_i32()?,
                new_sel_end: p.read_i32()?,
                candidates_start: p.read_i32()?,
                candidates_end: p.read_i32()?,
            }),
            cb::VIEW_CLICKED => ShellMsg::Ime(ImeEffect::ViewClicked { focus_changed: p.read_bool()? }),
            cb::UPDATE_CURSOR => ShellMsg::Ime(ImeEffect::UpdateCursor {
                rect: rbime::Rect { left: p.read_i32()?, top: p.read_i32()?, right: p.read_i32()?, bottom: p.read_i32()? },
            }),
            cb::UPDATE_CURSOR_ANCHOR_INFO => {
                let mut c = CursorAnchorInfo {
                    selection_start: p.read_i32()?,
                    selection_end: p.read_i32()?,
                    composing_text_start: p.read_i32()?,
                    composing_text: p.read_string16()?,
                    insertion_marker_horizontal: p.read_f32()?,
                    insertion_marker_top: p.read_f32()?,
                    insertion_marker_baseline: p.read_f32()?,
                    insertion_marker_bottom: p.read_f32()?,
                    insertion_marker_flags: p.read_i32()?,
                    ..Default::default()
                };
                if let Some(m) = read_f32_array(p)? {
                    for (i, v) in m.iter().take(9).enumerate() {
                        c.matrix[i] = *v;
                    }
                }
                ShellMsg::Ime(ImeEffect::UpdateCursorAnchorInfo { info: c })
            }
            cb::UPDATE_EXTRACTED_TEXT => ShellMsg::Ime(ImeEffect::UpdateExtractedText { token: p.read_i32()?, text: r_extracted(p)? }),
            cb::DISPLAY_COMPLETIONS => {
                let n = p.read_i32()?;
                let mut v = Vec::new();
                for _ in 0..n.max(0) {
                    v.push(CompletionInfo { id: p.read_i64()?, position: p.read_i32()?, text: p.read_string16()?, label: p.read_string16()? });
                }
                ShellMsg::Ime(ImeEffect::DisplayCompletions { completions: v })
            }
            cb::APP_PRIVATE_COMMAND => {
                let action = p.read_str16()?;
                let n = p.read_i32()?;
                let mut data = Vec::new();
                for _ in 0..n.max(0) {
                    data.push((p.read_str16()?, p.read_str16()?));
                }
                ShellMsg::Ime(ImeEffect::AppPrivateCommand { action, data })
            }
            cb::INVALIDATE_INPUT => ShellMsg::Ime(ImeEffect::InvalidateInput {
                editor_info: read_editor(p)?,
                connection: ConnectionId(p.read_i64()? as u64),
                session_id: p.read_i32()?,
            }),
            cb::REMOVE_IME_SURFACE => ShellMsg::Ime(ImeEffect::RemoveImeSurface),
            cb::SET_SESSION_ENABLED => ShellMsg::Ime(ImeEffect::SetSessionEnabled { session: SessionId(p.read_i64()? as u64), enabled: p.read_bool()? }),
            cb::FINISH_SESSION => ShellMsg::Ime(ImeEffect::FinishSession { session: SessionId(p.read_i64()? as u64) }),
            cb::CHANGE_SUBTYPE => {
                let subtype = if p.read_bool()? { Some(read_subtype_summary(p)?) } else { None };
                ShellMsg::Ime(ImeEffect::ChangeInputMethodSubtype { subtype })
            }
            cb::NAV_BUTTON_FLAGS_CHANGED => ShellMsg::Ime(ImeEffect::NavButtonFlagsChanged { flags: p.read_i32()? }),
            cb::INPUT_CONNECTION_RESULT => {
                let request = RequestId(p.read_i64()? as u64);
                let result = match p.read_i32()? {
                    0 => Err(IcFailure::TimedOut),
                    1 => Err(IcFailure::Cancelled),
                    2 => Err(IcFailure::Remote(p.read_str16()?)),
                    10 => Ok(IcReply::Text(p.read_string16()?)),
                    11 => Ok(IcReply::Int(p.read_i32()?)),
                    12 => Ok(IcReply::Bool(p.read_bool()?)),
                    13 => Ok(IcReply::ExtractedText(if p.read_bool()? { Some(r_extracted(p)?) } else { None })),
                    14 => Ok(IcReply::SurroundingText(if p.read_bool()? {
                        Some(SurroundingText { text: p.read_str16()?, selection_start: p.read_i32()?, selection_end: p.read_i32()?, offset: p.read_i32()? })
                    } else {
                        None
                    })),
                    15 => Ok(IcReply::TextBoundsInfoResult(p.read_i32()?)),
                    _ => return Err(BAD_VALUE),
                };
                ShellMsg::InputResult { request, result }
            }
            cb::IME_WINDOW_STATUS => ShellMsg::WindowStatus {
                display: p.read_i32()?,
                vis: p.read_i32()?,
                back_disposition: p.read_i32()?,
                show_switcher: p.read_bool()?,
            },
            cb::SHOW_PICKER => {
                let display = p.read_i32()?;
                let user = p.read_i32()?;
                let selected_ime = p.read_str16()?;
                let selected_subtype_index = p.read_i32()?;
                let n = p.read_i32()?;
                let mut items = Vec::new();
                for _ in 0..n.max(0) {
                    let ime_id = p.read_str16()?;
                    let subtype_index = p.read_i32()?;
                    let subtype = if p.read_bool()? { Some(read_subtype_summary(p)?) } else { None };
                    items.push(PickerItem { ime_id, subtype_index, subtype });
                }
                ShellMsg::ShowPicker { display, user, items, selected_ime, selected_subtype_index }
            }
            cb::HIDE_PICKER => ShellMsg::HidePicker { display: p.read_i32()? },
            cb::INPUT_METHOD_CHANGED => ShellMsg::InputMethodChanged { id: p.read_str16()? },
            cb::INPUT_METHOD_LIST_UPDATED => ShellMsg::ListUpdated { user: p.read_i32()? },
            _ => return Err(UNKNOWN_TRANSACTION),
        })
    }

    /// Hands the message to a keyboard implementation.
    pub fn apply(&self, k: &dyn ShellKeyboard) {
        match self {
            ShellMsg::Ime(e) => k.on_ime_effect(e),
            ShellMsg::InputResult { request, result } => k.input_connection_result(*request, result),
            ShellMsg::WindowStatus { display, vis, back_disposition, show_switcher } => {
                k.ime_window_status(*display, *vis, *back_disposition, *show_switcher)
            }
            ShellMsg::ShowPicker { display, user, items, selected_ime, selected_subtype_index } => {
                k.show_input_method_picker(*display, *user, items, selected_ime, *selected_subtype_index)
            }
            ShellMsg::HidePicker { display } => k.hide_input_method_picker(*display),
            ShellMsg::InputMethodChanged { id } => k.input_method_changed(id),
            ShellMsg::ListUpdated { user } => k.input_method_list_updated(*user),
        }
    }
}

fn w_extracted(p: &mut Parcel, t: &ExtractedText) {
    p.write_str16(&t.text);
    for v in [t.start_offset, t.partial_start_offset, t.partial_end_offset, t.selection_start, t.selection_end, t.flags] {
        p.write_i32(v);
    }
}

fn r_extracted(p: &mut Parcel) -> PResult<ExtractedText> {
    Ok(ExtractedText {
        text: p.read_str16()?,
        start_offset: p.read_i32()?,
        partial_start_offset: p.read_i32()?,
        partial_end_offset: p.read_i32()?,
        selection_start: p.read_i32()?,
        selection_end: p.read_i32()?,
        flags: p.read_i32()?,
    })
}

/// `ShowHideReason` from its discriminant (see the UNVERIFIED note on the enum).
pub fn reason_from_i32(v: i32) -> ShowHideReason {
    use ShowHideReason::*;
    [
        NotSet, ShowSoftInput, AttachNewInput, ShowSoftInputFromIme, HideSoftInput, HideSoftInputFromIme, ShowAutoEditorForwardNav,
        ShowStateVisibleForwardNav, ShowStateAlwaysVisible, ShowSettingsOnChange, HideSwitchUser, HideInvalidUser,
        HideUnspecifiedWindow, HideStateHiddenForwardNav, HideAlwaysHiddenState, HideSettingsOnChange,
        HideSameWindowFocusedWithoutEditor, HideRemoveClient, ShowRestoreImeVisibility, HideDisplayImePolicyHide,
        HideWindowGainedFocusWithoutEditor, HideWhenInputTargetInvisible, HideWindowLostFocus, ImeRequestedChangedListener, HideByPolicy,
    ]
    .into_iter()
    .find(|r| *r as i32 == v)
    .unwrap_or(NotSet)
}

// ------------------------------------------------------------------------------------------------
// service -> shell: the binder proxy of the callback
// ------------------------------------------------------------------------------------------------

/// Request id -> the shell's tag, for the editor requests it issued.
pub type Tags = Arc<Mutex<HashMap<RequestId, i64>>>;

/// A [`ShellKeyboard`] that forwards every effect to the shell's `IImeShellCallback` binder (oneway).
pub struct ShellCallbackProxy {
    binder: SpIBinder,
    tags: Tags,
}

impl ShellCallbackProxy {
    pub fn new(binder: SpIBinder, tags: Tags) -> Self {
        ShellCallbackProxy { binder, tags }
    }
    fn send(&self, m: ShellMsg) {
        let (code, p) = m.write();
        if let Err(st) = self.binder.transact(code, &p, FLAG_ONEWAY) {
            eprintln!("rbsvc-ime: shell callback {code} failed: status {st}");
        }
    }
}

impl ShellKeyboard for ShellCallbackProxy {
    fn on_ime_effect(&self, e: &ImeEffect) {
        if let ImeEffect::InputConnectionResult { request, result } = e {
            return self.input_connection_result(*request, result); // maps the request id to the shell's tag
        }
        self.send(ShellMsg::Ime(e.clone()));
    }
    fn input_connection_result(&self, request: RequestId, result: &IcResult) {
        let tag = self.tags.lock().unwrap_or_else(|e| e.into_inner()).remove(&request);
        // a request the shell did not tag keeps its own id with the top bit set (cannot clash with a tag >= 0)
        let id = tag.map(|t| t as u64).unwrap_or(request.0 | (1 << 63));
        self.send(ShellMsg::InputResult { request: RequestId(id), result: result.clone() });
    }
    fn ime_window_status(&self, display: DisplayId, vis: i32, back_disposition: i32, show_switcher: bool) {
        self.send(ShellMsg::WindowStatus { display, vis, back_disposition, show_switcher });
    }
    fn show_input_method_picker(&self, display: DisplayId, user: UserId, items: &[PickerItem], selected_ime: &str, selected_subtype_index: i32) {
        self.send(ShellMsg::ShowPicker { display, user, items: items.to_vec(), selected_ime: selected_ime.to_string(), selected_subtype_index });
    }
    fn hide_input_method_picker(&self, display: DisplayId) {
        self.send(ShellMsg::HidePicker { display });
    }
    fn input_method_changed(&self, id: &str) {
        self.send(ShellMsg::InputMethodChanged { id: id.to_string() });
    }
    fn input_method_list_updated(&self, user: UserId) {
        self.send(ShellMsg::ListUpdated { user });
    }
}

/// The shell side in Rust: `IImeShellCallback.Stub` over any [`ShellKeyboard`] (used by tests, and by a Rust
/// shell process).
pub struct ShellCallbackStub {
    kb: Arc<dyn ShellKeyboard>,
}

impl ShellCallbackStub {
    pub fn new(kb: Arc<dyn ShellKeyboard>) -> SpIBinder {
        SpIBinder::new_local(ShellCallbackStub { kb })
    }
}

impl Remotable for ShellCallbackStub {
    fn descriptor(&self) -> String {
        CALLBACK_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        match ShellMsg::read(code, data) {
            Ok(m) => {
                m.apply(&*self.kb);
                OK
            }
            Err(e) => e,
        }
    }
}

// ------------------------------------------------------------------------------------------------
// shell -> service
// ------------------------------------------------------------------------------------------------

struct ShellDeath {
    svc: Weak<ImeSvc>,
    bridge: Weak<BridgeState>,
    callback: SpIBinder,
}

impl DeathRecipient for ShellDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let (Some(svc), Some(b)) = (self.svc.upgrade(), self.bridge.upgrade()) {
            b.detach(&svc, Some(&self.callback), true);
        }
    }
}

struct BridgeState {
    tags: Tags,
    current: Mutex<Option<(SpIBinder, u64)>>,
}

impl BridgeState {
    /// Drops the connected shell (if it is `which`, or any when `None`). With `died`, tells the core the
    /// keyboard process is gone (`ime_binding_died` for the current binding).
    fn detach(&self, svc: &Arc<ImeSvc>, which: Option<&SpIBinder>, died: bool) {
        let cur = {
            let mut g = self.current.lock().unwrap_or_else(|e| e.into_inner());
            match (&*g, which) {
                (Some((b, _)), Some(w)) if !b.ptr_eq(w) => return,
                (None, _) => return,
                _ => {}
            }
            g.take()
        };
        if let Some((b, cookie)) = cur {
            if !died {
                let _ = b.unlink_to_death(cookie);
            }
        }
        svc.set_shell(None);
        self.tags.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if died {
            if let Some(token) = svc.read_core(|c| c.cur_ime_token(c.current_ime_user())) {
                svc.ime_binding_died(token);
            }
        }
    }
}

/// The `com.rubisco.IImeShell` service object.
pub struct ShellBridge {
    svc: Arc<ImeSvc>,
    state: Arc<BridgeState>,
}

impl ShellBridge {
    /// The binder to register as [`SERVICE_NAME`].
    pub fn new(svc: Arc<ImeSvc>) -> SpIBinder {
        SpIBinder::new_local(ShellBridge {
            svc,
            state: Arc::new(BridgeState { tags: Arc::new(Mutex::new(HashMap::new())), current: Mutex::new(None) }),
        })
    }

    fn connect(&self, callback: SpIBinder) {
        // replaces a previous shell
        self.state.detach(&self.svc, None, false);
        let death: Arc<dyn DeathRecipient> =
            Arc::new(ShellDeath { svc: Arc::downgrade(&self.svc), bridge: Arc::downgrade(&self.state), callback: callback.clone() });
        let cookie = callback.link_to_death(death).unwrap_or(0);
        *self.state.current.lock().unwrap_or_else(|e| e.into_inner()) = Some((callback.clone(), cookie));
        self.svc.set_shell(Some(Arc::new(ShellCallbackProxy::new(callback, self.state.tags.clone()))));
    }

    fn code_of(e: ImeError) -> i32 {
        match e {
            ImeError::InvalidImeToken => status::INVALID_IME_TOKEN,
            ImeError::StaleInput => status::STALE_INPUT,
            ImeError::NoActiveInput => status::NO_ACTIVE_INPUT,
            _ => status::REFUSED,
        }
    }

    fn st(r: Result<(), ImeError>) -> i32 {
        r.map(|_| status::OK).unwrap_or_else(Self::code_of)
    }

    fn flag(r: Result<bool, ImeError>) -> bool {
        r.unwrap_or(false)
    }

    /// An editor operation; `tag` registers the answer's id.
    fn editor(&self, input: i64, call: IcCall, tag: Option<i64>) -> i32 {
        let tags = self.state.tags.clone();
        let r = self.svc.ime_call_input_connection_with(InputToken(input as u64), call, move |r| {
            if let (Ok(Some(req)), Some(t)) = (r, tag) {
                tags.lock().unwrap_or_else(|e| e.into_inner()).insert(*req, t);
            }
        });
        match r {
            Ok(_) => status::OK,
            Err(e) => Self::code_of(e),
        }
    }

    fn dispatch(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> PResult<()> {
        let svc = &self.svc;
        let tok = |d: &mut Parcel| -> PResult<ImeToken> { Ok(ImeToken(d.read_i64()? as u64)) };
        let int = |reply: &mut Parcel, v: i32| {
            rbbinder::Status::write_ok(reply);
            reply.write_i32(v);
        };
        let boolean = |reply: &mut Parcel, v: bool| {
            rbbinder::Status::write_ok(reply);
            reply.write_bool(v);
        };
        match code {
            tx::CONNECT => {
                let cb = d.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                self.connect(cb);
                rbbinder::Status::write_ok(reply);
            }
            tx::DISCONNECT => {
                self.state.detach(svc, None, false);
                rbbinder::Status::write_ok(reply);
            }
            tx::IME_CONNECTED => boolean(reply, svc.ime_connected(tok(d)?)),
            tx::IME_DISCONNECTED => boolean(reply, svc.ime_disconnected(tok(d)?)),
            tx::IME_BINDING_DIED => boolean(reply, svc.ime_binding_died(tok(d)?)),
            tx::IME_WINDOW_VISIBLE => {
                let t = tok(d)?;
                int(reply, Self::st(svc.ime_window_visible(t, d.read_i32()?)));
            }
            tx::IME_WINDOW_HIDDEN => int(reply, Self::st(svc.ime_window_hidden(tok(d)?))),
            tx::IME_SET_WINDOW_STATUS => {
                let t = tok(d)?;
                let (vis, back) = (d.read_i32()?, d.read_i32()?);
                int(reply, Self::st(svc.ime_set_window_status(t, vis, back)));
            }
            tx::IME_REPORT_START_INPUT => {
                let t = tok(d)?;
                let i = InputToken(d.read_i64()? as u64);
                int(reply, Self::st(svc.ime_report_start_input(t, i)));
            }
            tx::IME_REPORT_FULLSCREEN_MODE => {
                let t = tok(d)?;
                int(reply, Self::st(svc.ime_report_fullscreen_mode(t, d.read_bool()?)));
            }
            tx::IME_SHOW_MY_SOFT_INPUT => int(reply, Self::st(svc.ime_show_my_soft_input(tok(d)?))),
            tx::IME_HIDE_MY_SOFT_INPUT => int(reply, Self::st(svc.ime_hide_my_soft_input(tok(d)?))),
            tx::IME_SET_INPUT_METHOD => {
                let t = tok(d)?;
                let id = d.read_str16()?;
                let hash = d.read_i32()?;
                // resolve the subtype by hash among the IME's declared ones
                let st = if hash == 0 {
                    None
                } else {
                    let list = svc.with_core(|c| c.get_input_method_list(USER_SYSTEM, 0));
                    list.iter().find(|i| i.id == id).and_then(|i| i.subtypes.iter().find(|s| s.hash_code() == hash).cloned())
                };
                int(reply, Self::st(svc.ime_set_input_method(t, &id, st.as_ref())));
            }
            tx::IME_SWITCH_TO_NEXT => {
                let t = tok(d)?;
                boolean(reply, Self::flag(svc.ime_switch_to_next_input_method(t, d.read_bool()?)));
            }
            tx::IME_SWITCH_TO_PREVIOUS => boolean(reply, Self::flag(svc.ime_switch_to_previous_input_method(tok(d)?))),
            tx::IME_SHOULD_OFFER_SWITCHING => {
                boolean(reply, Self::flag(svc.ime_should_offer_switching_to_next_input_method(tok(d)?)))
            }
            tx::IME_SWITCH_BUTTON_CLICK => {
                let t = tok(d)?;
                int(reply, Self::st(svc.ime_switch_button_click(t, d.read_i32()?)));
            }
            tx::IME_NOTIFY_USER_ACTION => int(reply, Self::st(svc.ime_notify_user_action(tok(d)?))),
            tx::IME_SEND_BACK_RESULT => {
                let id = d.read_i64()? as u64;
                let c = d.read_i32()?;
                int(reply, if svc.send_ime_back_result(id, c) { status::OK } else { status::REFUSED });
            }

            // ---- editor operations
            tx::COMMIT_TEXT | tx::SET_COMPOSING_TEXT => {
                let input = d.read_i64()?;
                let text = d.read_str16()?;
                let n = d.read_i32()?;
                let call = if code == tx::COMMIT_TEXT {
                    IcCall::CommitText { text, new_cursor_position: n, attribute: None }
                } else {
                    IcCall::SetComposingText { text, new_cursor_position: n, attribute: None }
                };
                int(reply, self.editor(input, call, None));
            }
            tx::FINISH_COMPOSING_TEXT => int(reply, self.editor(d.read_i64()?, IcCall::FinishComposingText, None)),
            tx::DELETE_SURROUNDING_TEXT | tx::DELETE_SURROUNDING_TEXT_IN_CODE_POINTS => {
                let input = d.read_i64()?;
                let (b, a) = (d.read_i32()?, d.read_i32()?);
                let call = if code == tx::DELETE_SURROUNDING_TEXT {
                    IcCall::DeleteSurroundingText { before_length: b, after_length: a }
                } else {
                    IcCall::DeleteSurroundingTextInCodePoints { before_length: b, after_length: a }
                };
                int(reply, self.editor(input, call, None));
            }
            tx::SEND_KEY_EVENT => {
                let input = d.read_i64()?;
                let (action, key_code, meta) = (d.read_i32()?, d.read_i32()?, d.read_i32()?);
                let now = svc.scheduler.now_ms() as i64;
                let mut ev = KeyEvent::soft(action, key_code, now);
                ev.meta_state = meta;
                int(reply, self.editor(input, IcCall::SendKeyEvent { event: ev }, None));
            }
            tx::PERFORM_EDITOR_ACTION => {
                let input = d.read_i64()?;
                int(reply, self.editor(input, IcCall::PerformEditorAction { action_code: d.read_i32()? }, None));
            }
            tx::SET_SELECTION => {
                let input = d.read_i64()?;
                let (s, e) = (d.read_i32()?, d.read_i32()?);
                int(reply, self.editor(input, IcCall::SetSelection { start: s, end: e }, None));
            }
            tx::SET_COMPOSING_REGION => {
                let input = d.read_i64()?;
                let (s, e) = (d.read_i32()?, d.read_i32()?);
                int(reply, self.editor(input, IcCall::SetComposingRegion { start: s, end: e, attribute: None }, None));
            }
            tx::BEGIN_BATCH_EDIT => int(reply, self.editor(d.read_i64()?, IcCall::BeginBatchEdit, None)),
            tx::END_BATCH_EDIT => int(reply, self.editor(d.read_i64()?, IcCall::EndBatchEdit, None)),
            tx::GET_TEXT_BEFORE_CURSOR | tx::GET_TEXT_AFTER_CURSOR => {
                let input = d.read_i64()?;
                let (length, flags) = (d.read_i32()?, d.read_i32()?);
                let tag = d.read_i64()?;
                let call = if code == tx::GET_TEXT_BEFORE_CURSOR {
                    IcCall::GetTextBeforeCursor { length, flags }
                } else {
                    IcCall::GetTextAfterCursor { length, flags }
                };
                int(reply, self.editor(input, call, Some(tag)));
            }
            tx::GET_SELECTED_TEXT => {
                let input = d.read_i64()?;
                let flags = d.read_i32()?;
                let tag = d.read_i64()?;
                int(reply, self.editor(input, IcCall::GetSelectedText { flags }, Some(tag)));
            }
            tx::GET_SURROUNDING_TEXT => {
                let input = d.read_i64()?;
                let (b, a, flags) = (d.read_i32()?, d.read_i32()?, d.read_i32()?);
                let tag = d.read_i64()?;
                int(reply, self.editor(input, IcCall::GetSurroundingText { before_length: b, after_length: a, flags }, Some(tag)));
            }
            tx::GET_CURSOR_CAPS_MODE => {
                let input = d.read_i64()?;
                let m = d.read_i32()?;
                let tag = d.read_i64()?;
                int(reply, self.editor(input, IcCall::GetCursorCapsMode { req_modes: m }, Some(tag)));
            }
            tx::REQUEST_CURSOR_UPDATES => {
                let input = d.read_i64()?;
                let (mode, filter) = (d.read_i32()?, d.read_i32()?);
                let tag = d.read_i64()?;
                let display = DEFAULT_DISPLAY;
                let call = IcCall::RequestCursorUpdates {
                    cursor_update_mode: mode,
                    cursor_update_filter: if filter < 0 { None } else { Some(filter) },
                    ime_display_id: display,
                };
                int(reply, self.editor(input, call, Some(tag)));
            }
            tx::SET_IME_CONSUMES_INPUT => {
                let input = d.read_i64()?;
                int(reply, self.editor(input, IcCall::SetImeConsumesInput { ime_consumes_input: d.read_bool()? }, None));
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

impl Remotable for ShellBridge {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(rbbinder::FIRST_CALL_TRANSACTION..=rbbinder::binder::LAST_CALL_TRANSACTION).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(DESCRIPTOR) {
            rbbinder::Status::security("Binder invocation to an incorrect interface").write_header(reply);
            return OK;
        }
        // Only system-level callers (the shell runs as system) may drive the keyboard.
        let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
        if !self.svc.perms.check("com.rubisco.permission.IME_SHELL", pid, uid) {
            rbbinder::Status::security("not the Rubisco shell").write_header(reply);
            return OK;
        }
        match self.dispatch(code, data, reply) {
            Ok(()) => OK,
            Err(e) => e,
        }
    }
}
