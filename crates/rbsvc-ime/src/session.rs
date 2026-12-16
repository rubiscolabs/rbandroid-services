//! `IInputMethodSession`: the per-session stub binder the app receives in `InputBindResult.method` and calls
//! (all `oneway`) to report selection, cursor, completions...
//!
//! The generated stub handles `updateSelection`, `viewClicked`, `updateCursor`, `appPrivateCommand`,
//! `finishSession`, `removeImeSurface`, `finishInput`. The ones with unmapped Java parcelables
//! (`updateExtractedText`, `displayCompletions`, `updateCursorAnchorInfo`, `invalidateInput`) are read here.
//! A call from a session that is not the enabled one is dropped by the core.

use std::sync::{Arc, Weak};

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Remotable, SpIBinder};
use rbifaces::r#gen::com::android::internal::inputmethod::i_input_method_session::{
    self as isess, IInputMethodSession, InputMethodSessionStub,
};
use rbime::*;

use crate::parcelables::*;
use crate::svc::ImeSvc;
use crate::wire::*;

struct SessionImpl {
    svc: Weak<ImeSvc>,
    id: SessionId,
}

impl SessionImpl {
    fn svc(&self) -> rbbinder::Result<Arc<ImeSvc>> {
        self.svc.upgrade().ok_or(rbbinder::Status::Transport(DEAD_OBJECT))
    }
}

impl IInputMethodSession for SessionImpl {
    fn update_selection(&self, o_s: i32, o_e: i32, n_s: i32, n_e: i32, c_s: i32, c_e: i32) -> rbbinder::Result<()> {
        let id = self.id;
        self.svc()?.with_core(|c| c.session_update_selection(id, o_s, o_e, n_s, n_e, c_s, c_e));
        Ok(())
    }
    fn view_clicked(&self, focus_changed: bool) -> rbbinder::Result<()> {
        let id = self.id;
        self.svc()?.with_core(|c| c.session_view_clicked(id, focus_changed));
        Ok(())
    }
    fn update_cursor(&self, r: &rbabi_base::Rect) -> rbbinder::Result<()> {
        let id = self.id;
        let r = rbime::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        self.svc()?.with_core(|c| c.session_update_cursor(id, r));
        Ok(())
    }
    fn app_private_command(&self, action: &str, data: &rbabi_intent::Bundle) -> rbbinder::Result<()> {
        let id = self.id;
        let (a, d) = (action.to_string(), pairs_from_bundle(data));
        self.svc()?.with_core(|c| c.session_app_private_command(id, a, d));
        Ok(())
    }
    fn finish_session(&self) -> rbbinder::Result<()> {
        // The app never calls it (Android's IMS finishes the session itself); `FinishSession` is an effect.
        Ok(())
    }
    fn remove_ime_surface(&self) -> rbbinder::Result<()> {
        let id = self.id;
        self.svc()?.with_core(|c| c.session_remove_ime_surface(id));
        Ok(())
    }
    fn finish_input(&self) -> rbbinder::Result<()> {
        let id = self.id;
        self.svc()?.with_core(|c| c.session_finish_input(id));
        Ok(())
    }
}

/// The binder object of one session.
pub struct SessionBinder {
    svc: Weak<ImeSvc>,
    id: SessionId,
    stub: InputMethodSessionStub<SessionImpl>,
}

impl SessionBinder {
    pub fn new(svc: Weak<ImeSvc>, id: SessionId) -> SpIBinder {
        SpIBinder::new_local(SessionBinder { svc: svc.clone(), id, stub: InputMethodSessionStub::new(SessionImpl { svc, id }) })
    }

    /// The session this binder stands for.
    pub fn session_id(&self) -> SessionId {
        self.id
    }

    fn handle(&self, code: u32, data: &mut Parcel) -> PResult<()> {
        use isess::transactions as t;
        let svc = self.svc.upgrade().ok_or(DEAD_OBJECT)?;
        let id = self.id;
        match code {
            t::UPDATE_EXTRACTED_TEXT => {
                let token = data.read_i32()?;
                let text = read_typed(data, read_extracted_text)?.ok_or(UNEXPECTED_NULL)?;
                svc.with_core(|c| c.session_update_extracted_text(id, token, text));
            }
            t::DISPLAY_COMPLETIONS => {
                // `in CompletionInfo[]`: writeTypedArray
                let v = read_typed_list(data, read_completion_info)?.unwrap_or_default();
                svc.with_core(|c| c.session_display_completions(id, v));
            }
            t::UPDATE_CURSOR_ANCHOR_INFO => {
                let info = read_typed(data, read_cursor_anchor_info)?.ok_or(UNEXPECTED_NULL)?;
                svc.with_core(|c| c.session_update_cursor_anchor_info(id, info));
            }
            t::INVALIDATE_INPUT => {
                let wire = read_typed(data, WireEditorInfo::read)?.ok_or(UNEXPECTED_NULL)?;
                let conn = data.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                let session_id = data.read_i32()?;
                let cid = ConnectionId(svc.registry().connections.intern(&conn));
                let ei = wire.to_core();
                svc.with_core(|c| c.session_invalidate_input(id, ei, cid, session_id));
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

impl Remotable for SessionBinder {
    fn descriptor(&self) -> String {
        isess::DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        use isess::transactions as t;
        match code {
            t::UPDATE_EXTRACTED_TEXT | t::DISPLAY_COMPLETIONS | t::UPDATE_CURSOR_ANCHOR_INFO | t::INVALIDATE_INPUT => {
                if !data.enforce_interface(isess::DESCRIPTOR) {
                    return rbaidl::rt::wrong_interface(reply, flags & rbbinder::FLAG_ONEWAY != 0);
                }
                match self.handle(code, data) {
                    Ok(()) => OK,
                    Err(e) => e,
                }
            }
            _ => self.stub.on_transact(code, data, reply, flags),
        }
    }
}
