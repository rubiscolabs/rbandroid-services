//! `IRemoteInputConnection` (`com.android.internal.inputmethod.IRemoteInputConnection`, all `oneway`): the
//! transaction codec for every [`IcCall`], both directions.
//!
//! The generated stub/proxy cannot do this interface (`InputConnectionCommandHeader` and `AndroidFuture` are not
//! mapped), so the arguments are written here, following the Java AIDL backend (`in` parcelables are typed
//! objects: `int 1` + `writeToParcel`; `CharSequence` is `int 1` + `TextUtils.writeToParcel`; `Bundle` is a typed
//! object whose body is `Bundle.writeToParcel`). Transaction codes come from the generated module.
//!
//! [`encode`] is what the service sends to the app; [`decode`] is the app's side (used by the tests' fake app and
//! by anything that wants to act as an editor).

use rbabi_intent::Bundle;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, SpIBinder};
use rbifaces::r#gen::com::android::internal::inputmethod::i_remote_input_connection as ic;

use crate::future;
use crate::parcelables::*;
use crate::wire::*;
use rbime::*;

pub const DESCRIPTOR: &str = ic::DESCRIPTOR;

/// How a request/response call is answered: an `AndroidFuture` for most, a `ResultReceiver` for
/// `requestTextBoundsInfo`.
#[derive(Debug, Clone)]
pub enum Reply {
    /// `AndroidFuture`: a binder to `IAndroidFuture.complete` (when the future was not yet done).
    Future(SpIBinder),
    /// `ResultReceiver`: a binder to `IResultReceiver.send`.
    Receiver(SpIBinder),
}

fn write_cs_arg(p: &mut Parcel, s: &str) {
    p.write_i32(1);
    write_text(p, Some(s));
}

fn read_cs_arg(p: &mut Parcel) -> PResult<String> {
    if p.read_i32()? == 0 {
        return Ok(String::new());
    }
    Ok(read_text(p)?.unwrap_or_default())
}

fn write_attr(p: &mut Parcel, a: Option<&TextAttribute>) {
    write_typed(p, a, |a, p| write_text_attribute(p, a));
}

fn write_bundle_arg(p: &mut Parcel, b: &[(String, String)]) {
    use rbbinder::Parcelable;
    p.write_i32(1);
    bundle_from_pairs(b).write_to_parcel(p);
}

fn read_bundle_arg(p: &mut Parcel) -> PResult<Vec<(String, String)>> {
    use rbbinder::Parcelable;
    if p.read_i32()? == 0 {
        return Ok(Vec::new());
    }
    Ok(pairs_from_bundle(&Bundle::read_from_parcel(p)?))
}

/// Builds the transaction (`code`, data parcel with interface token and header) of `call` on a connection
/// whose current session id is `session_id`. `reply` is the future / receiver binder for the calls that answer
/// (ignored for the others; a call that answers with `None` writes a *null* object, which the app ignores).
pub fn encode(call: &IcCall, session_id: i32, reply: Option<&SpIBinder>) -> (u32, Parcel) {
    use IcCall::*;
    let mut p = Parcel::new();
    p.write_interface_token(DESCRIPTOR);
    InputConnectionCommandHeader(session_id).write_arg(&mut p);
    let fut = |p: &mut Parcel| future::write_pending_future(p, reply);
    let code = match call {
        GetTextBeforeCursor { length, flags } => {
            p.write_i32(*length);
            p.write_i32(*flags);
            fut(&mut p);
            ic::transactions::GET_TEXT_BEFORE_CURSOR
        }
        GetTextAfterCursor { length, flags } => {
            p.write_i32(*length);
            p.write_i32(*flags);
            fut(&mut p);
            ic::transactions::GET_TEXT_AFTER_CURSOR
        }
        GetCursorCapsMode { req_modes } => {
            p.write_i32(*req_modes);
            fut(&mut p);
            ic::transactions::GET_CURSOR_CAPS_MODE
        }
        GetExtractedText { request, flags } => {
            write_typed(&mut p, Some(request), |r, p| write_extracted_text_request(p, r));
            p.write_i32(*flags);
            fut(&mut p);
            ic::transactions::GET_EXTRACTED_TEXT
        }
        DeleteSurroundingText { before_length, after_length } => {
            p.write_i32(*before_length);
            p.write_i32(*after_length);
            ic::transactions::DELETE_SURROUNDING_TEXT
        }
        DeleteSurroundingTextInCodePoints { before_length, after_length } => {
            p.write_i32(*before_length);
            p.write_i32(*after_length);
            ic::transactions::DELETE_SURROUNDING_TEXT_IN_CODE_POINTS
        }
        SetComposingText { text, new_cursor_position, attribute } => {
            write_cs_arg(&mut p, text);
            p.write_i32(*new_cursor_position);
            if attribute.is_some() {
                write_attr(&mut p, attribute.as_ref());
                ic::transactions::SET_COMPOSING_TEXT_WITH_TEXT_ATTRIBUTE
            } else {
                ic::transactions::SET_COMPOSING_TEXT
            }
        }
        FinishComposingText => ic::transactions::FINISH_COMPOSING_TEXT,
        CommitText { text, new_cursor_position, attribute } => {
            write_cs_arg(&mut p, text);
            p.write_i32(*new_cursor_position);
            if attribute.is_some() {
                write_attr(&mut p, attribute.as_ref());
                ic::transactions::COMMIT_TEXT_WITH_TEXT_ATTRIBUTE
            } else {
                ic::transactions::COMMIT_TEXT
            }
        }
        CommitCompletion { completion } => {
            write_typed(&mut p, Some(completion), |c, p| write_completion_info(p, c));
            ic::transactions::COMMIT_COMPLETION
        }
        CommitCorrection { correction } => {
            write_typed(&mut p, Some(correction), |c, p| write_correction_info(p, c));
            ic::transactions::COMMIT_CORRECTION
        }
        SetSelection { start, end } => {
            p.write_i32(*start);
            p.write_i32(*end);
            ic::transactions::SET_SELECTION
        }
        PerformEditorAction { action_code } => {
            p.write_i32(*action_code);
            ic::transactions::PERFORM_EDITOR_ACTION
        }
        PerformContextMenuAction { id } => {
            p.write_i32(*id);
            ic::transactions::PERFORM_CONTEXT_MENU_ACTION
        }
        BeginBatchEdit => ic::transactions::BEGIN_BATCH_EDIT,
        EndBatchEdit => ic::transactions::END_BATCH_EDIT,
        SendKeyEvent { event } => {
            write_typed(&mut p, Some(event), |k, p| write_key_event(p, k));
            ic::transactions::SEND_KEY_EVENT
        }
        ClearMetaKeyStates { states } => {
            p.write_i32(*states);
            ic::transactions::CLEAR_META_KEY_STATES
        }
        PerformSpellCheck => ic::transactions::PERFORM_SPELL_CHECK,
        PerformPrivateCommand { action, data } => {
            p.write_str16(action);
            write_bundle_arg(&mut p, data);
            ic::transactions::PERFORM_PRIVATE_COMMAND
        }
        SetComposingRegion { start, end, attribute } => {
            p.write_i32(*start);
            p.write_i32(*end);
            if attribute.is_some() {
                write_attr(&mut p, attribute.as_ref());
                ic::transactions::SET_COMPOSING_REGION_WITH_TEXT_ATTRIBUTE
            } else {
                ic::transactions::SET_COMPOSING_REGION
            }
        }
        GetSelectedText { flags } => {
            p.write_i32(*flags);
            fut(&mut p);
            ic::transactions::GET_SELECTED_TEXT
        }
        RequestCursorUpdates { cursor_update_mode, cursor_update_filter, ime_display_id } => {
            p.write_i32(*cursor_update_mode);
            match cursor_update_filter {
                None => {
                    p.write_i32(*ime_display_id);
                    fut(&mut p);
                    ic::transactions::REQUEST_CURSOR_UPDATES
                }
                Some(f) => {
                    p.write_i32(*f);
                    p.write_i32(*ime_display_id);
                    fut(&mut p);
                    ic::transactions::REQUEST_CURSOR_UPDATES_WITH_FILTER
                }
            }
        }
        RequestTextBoundsInfo { bounds } => {
            write_typed(&mut p, Some(bounds), |b, p| {
                p.write_f32(b.left);
                p.write_f32(b.top);
                p.write_f32(b.right);
                p.write_f32(b.bottom);
            });
            // ResultReceiver: typed object holding one strong binder
            match reply {
                Some(_) => {
                    p.write_i32(1);
                    p.write_strong_binder(reply);
                }
                None => p.write_i32(0),
            }
            ic::transactions::REQUEST_TEXT_BOUNDS_INFO
        }
        CommitContent { info, flags, opts } => {
            write_typed(&mut p, Some(info), |i, p| write_input_content_info(p, i));
            p.write_i32(*flags);
            write_bundle_arg(&mut p, opts);
            fut(&mut p);
            ic::transactions::COMMIT_CONTENT
        }
        GetSurroundingText { before_length, after_length, flags } => {
            p.write_i32(*before_length);
            p.write_i32(*after_length);
            p.write_i32(*flags);
            fut(&mut p);
            ic::transactions::GET_SURROUNDING_TEXT
        }
        SetImeConsumesInput { ime_consumes_input } => {
            p.write_bool(*ime_consumes_input);
            ic::transactions::SET_IME_CONSUMES_INPUT
        }
        ReplaceText { start, end, text, new_cursor_position, attribute } => {
            p.write_i32(*start);
            p.write_i32(*end);
            write_cs_arg(&mut p, text);
            p.write_i32(*new_cursor_position);
            write_attr(&mut p, attribute.as_ref());
            ic::transactions::REPLACE_TEXT
        }
    };
    (code, p)
}

/// One call as the app's `IRemoteInputConnection` stub receives it.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub session_id: i32,
    pub call: IcCall,
    /// The future / receiver to answer through, if the call has one and it was not already completed.
    pub reply: Option<Reply>,
}

/// Parses a transaction of `IRemoteInputConnection` (the interface token is checked). `BAD_VALUE` for the
/// methods that are not modelled (`performHandwritingGesture`, ...).
pub fn decode(code: u32, data: &mut Parcel) -> PResult<Decoded> {
    use ic::transactions as t;
    if !data.enforce_interface(DESCRIPTOR) {
        return Err(PERMISSION_DENIED);
    }
    let session_id = InputConnectionCommandHeader::read_arg(data)?.0;
    let mut reply = None;
    let fut = |p: &mut Parcel, reply: &mut Option<Reply>| -> PResult<()> {
        *reply = future::read_future_arg(p)?.map(Reply::Future);
        Ok(())
    };
    let call = match code {
        t::GET_TEXT_BEFORE_CURSOR => {
            let c = IcCall::GetTextBeforeCursor { length: data.read_i32()?, flags: data.read_i32()? };
            fut(data, &mut reply)?;
            c
        }
        t::GET_TEXT_AFTER_CURSOR => {
            let c = IcCall::GetTextAfterCursor { length: data.read_i32()?, flags: data.read_i32()? };
            fut(data, &mut reply)?;
            c
        }
        t::GET_CURSOR_CAPS_MODE => {
            let c = IcCall::GetCursorCapsMode { req_modes: data.read_i32()? };
            fut(data, &mut reply)?;
            c
        }
        t::GET_EXTRACTED_TEXT => {
            let request = read_typed(data, read_extracted_text_request)?.ok_or(UNEXPECTED_NULL)?;
            let c = IcCall::GetExtractedText { request, flags: data.read_i32()? };
            fut(data, &mut reply)?;
            c
        }
        t::DELETE_SURROUNDING_TEXT => {
            IcCall::DeleteSurroundingText { before_length: data.read_i32()?, after_length: data.read_i32()? }
        }
        t::DELETE_SURROUNDING_TEXT_IN_CODE_POINTS => {
            IcCall::DeleteSurroundingTextInCodePoints { before_length: data.read_i32()?, after_length: data.read_i32()? }
        }
        t::SET_COMPOSING_TEXT | t::SET_COMPOSING_TEXT_WITH_TEXT_ATTRIBUTE => {
            let text = read_cs_arg(data)?;
            let new_cursor_position = data.read_i32()?;
            let attribute = if code == t::SET_COMPOSING_TEXT_WITH_TEXT_ATTRIBUTE {
                read_typed(data, read_text_attribute)?
            } else {
                None
            };
            IcCall::SetComposingText { text, new_cursor_position, attribute }
        }
        t::FINISH_COMPOSING_TEXT => IcCall::FinishComposingText,
        t::COMMIT_TEXT | t::COMMIT_TEXT_WITH_TEXT_ATTRIBUTE => {
            let text = read_cs_arg(data)?;
            let new_cursor_position = data.read_i32()?;
            let attribute =
                if code == t::COMMIT_TEXT_WITH_TEXT_ATTRIBUTE { read_typed(data, read_text_attribute)? } else { None };
            IcCall::CommitText { text, new_cursor_position, attribute }
        }
        t::COMMIT_COMPLETION => IcCall::CommitCompletion {
            completion: read_typed(data, read_completion_info)?.ok_or(UNEXPECTED_NULL)?,
        },
        t::COMMIT_CORRECTION => IcCall::CommitCorrection {
            correction: read_typed(data, read_correction_info)?.ok_or(UNEXPECTED_NULL)?,
        },
        t::SET_SELECTION => IcCall::SetSelection { start: data.read_i32()?, end: data.read_i32()? },
        t::PERFORM_EDITOR_ACTION => IcCall::PerformEditorAction { action_code: data.read_i32()? },
        t::PERFORM_CONTEXT_MENU_ACTION => IcCall::PerformContextMenuAction { id: data.read_i32()? },
        t::BEGIN_BATCH_EDIT => IcCall::BeginBatchEdit,
        t::END_BATCH_EDIT => IcCall::EndBatchEdit,
        t::SEND_KEY_EVENT => IcCall::SendKeyEvent { event: read_typed(data, read_key_event)?.ok_or(UNEXPECTED_NULL)? },
        t::CLEAR_META_KEY_STATES => IcCall::ClearMetaKeyStates { states: data.read_i32()? },
        t::PERFORM_SPELL_CHECK => IcCall::PerformSpellCheck,
        t::PERFORM_PRIVATE_COMMAND => {
            let action = data.read_str16()?;
            IcCall::PerformPrivateCommand { action, data: read_bundle_arg(data)? }
        }
        t::SET_COMPOSING_REGION | t::SET_COMPOSING_REGION_WITH_TEXT_ATTRIBUTE => {
            let (start, end) = (data.read_i32()?, data.read_i32()?);
            let attribute = if code == t::SET_COMPOSING_REGION_WITH_TEXT_ATTRIBUTE {
                read_typed(data, read_text_attribute)?
            } else {
                None
            };
            IcCall::SetComposingRegion { start, end, attribute }
        }
        t::GET_SELECTED_TEXT => {
            let c = IcCall::GetSelectedText { flags: data.read_i32()? };
            fut(data, &mut reply)?;
            c
        }
        t::REQUEST_CURSOR_UPDATES => {
            let mode = data.read_i32()?;
            let c = IcCall::RequestCursorUpdates {
                cursor_update_mode: mode,
                cursor_update_filter: None,
                ime_display_id: data.read_i32()?,
            };
            fut(data, &mut reply)?;
            c
        }
        t::REQUEST_CURSOR_UPDATES_WITH_FILTER => {
            let mode = data.read_i32()?;
            let filter = data.read_i32()?;
            let c = IcCall::RequestCursorUpdates {
                cursor_update_mode: mode,
                cursor_update_filter: Some(filter),
                ime_display_id: data.read_i32()?,
            };
            fut(data, &mut reply)?;
            c
        }
        t::REQUEST_TEXT_BOUNDS_INFO => {
            let bounds = read_typed(data, |p| {
                Ok(RectF { left: p.read_f32()?, top: p.read_f32()?, right: p.read_f32()?, bottom: p.read_f32()? })
            })?
            .ok_or(UNEXPECTED_NULL)?;
            if data.read_i32()? != 0 {
                reply = data.read_strong_binder()?.map(Reply::Receiver);
            }
            IcCall::RequestTextBoundsInfo { bounds }
        }
        t::COMMIT_CONTENT => {
            let info = read_typed(data, read_input_content_info)?.ok_or(UNEXPECTED_NULL)?;
            let flags = data.read_i32()?;
            let opts = read_bundle_arg(data)?;
            fut(data, &mut reply)?;
            IcCall::CommitContent { info, flags, opts }
        }
        t::GET_SURROUNDING_TEXT => {
            let c = IcCall::GetSurroundingText {
                before_length: data.read_i32()?,
                after_length: data.read_i32()?,
                flags: data.read_i32()?,
            };
            fut(data, &mut reply)?;
            c
        }
        t::SET_IME_CONSUMES_INPUT => IcCall::SetImeConsumesInput { ime_consumes_input: data.read_bool()? },
        t::REPLACE_TEXT => {
            let start = data.read_i32()?;
            let end = data.read_i32()?;
            let text = read_cs_arg(data)?;
            let new_cursor_position = data.read_i32()?;
            let attribute = read_typed(data, read_text_attribute)?;
            IcCall::ReplaceText { start, end, text, new_cursor_position, attribute }
        }
        _ => return Err(BAD_VALUE),
    };
    Ok(Decoded { session_id, call, reply })
}
