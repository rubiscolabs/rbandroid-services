//! `android.app.IActivityClientController`: what a running activity calls (`ActivityClient`).
//!
//! [`AccBinder`] decodes by hand the transactions whose arguments are nullable in practice (`activityIdle`'s
//! `config`, `finishActivity`'s `data`, `convertToTranslucent`'s `options`...), whose return value may be null
//! (`getCallingPackage`...) or whose types are unmapped (`activityStopped`, `setTaskDescription`, the PiP
//! calls), and delegates the rest to the generated stub over [`AccImpl`].

use std::sync::Arc;

use rbabi_app::Configuration as WireConfig;
use rbabi_intent::{Bundle, ComponentName as WireComponent, Intent as WireIntent, Uri};
use rbabi_lifecycle::*;
use rbbinder::{Parcel, Remotable, SpIBinder, Status, StatusT, FLAG_ONEWAY};
use rbifaces::r#gen::android::app::i_activity_client_controller::{
    transactions as tx, ActivityClientControllerStub, IActivityClientController, DESCRIPTOR,
};
use rbtask::{ActivityToken, TaskError};

use crate::convert::*;
use crate::service::*;
use crate::wire::*;

pub const HAND_CODED: &[(u32, &str)] = &[
    (tx::ACTIVITY_IDLE, "null config"),
    (tx::ACTIVITY_STOPPED, "HandoffActivityData unmapped"),
    (tx::REPORT_SIZE_CONFIGURATIONS, "SizeConfigurationBuckets unmapped"),
    (tx::NAVIGATE_UP_TO, "null resultData"),
    (tx::FINISH_ACTIVITY, "null data"),
    (tx::GET_ACTIVITY_TOKEN_BELOW, "nullable IBinder return"),
    (tx::GET_CALLING_ACTIVITY, "nullable ComponentName return"),
    (tx::GET_CALLING_PACKAGE, "nullable String return"),
    (tx::GET_LAUNCHED_FROM_PACKAGE, "nullable String return"),
    (tx::GET_ACTIVITY_CALLER_PACKAGE, "nullable String return"),
    (tx::CONVERT_TO_TRANSLUCENT, "null options"),
    (tx::SHOW_ASSIST_FROM_ACTIVITY, "null args"),
    (tx::START_LOCAL_VOICE_INTERACTION, "null options"),
    (tx::ENTER_PICTURE_IN_PICTURE_MODE, "PictureInPictureParams unmapped"),
    (tx::SET_PICTURE_IN_PICTURE_PARAMS, "PictureInPictureParams unmapped"),
    (tx::SET_TASK_DESCRIPTION, "TaskDescription unmapped"),
    (tx::DISMISS_KEYGUARD, "null callback/message"),
    (tx::REGISTER_REMOTE_ANIMATIONS, "RemoteAnimationDefinition unmapped"),
];

/// The `IActivityClientController` binder.
pub struct AccBinder {
    svc: TaskService,
    stub: ActivityClientControllerStub<AccImpl>,
}

impl AccBinder {
    pub fn new(svc: TaskService) -> AccBinder {
        AccBinder { stub: ActivityClientControllerStub::new(AccImpl { svc: svc.clone() }), svc }
    }

    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::Local(Arc::new(self))
    }

    fn token(&self, b: &SpIBinder) -> Option<ActivityToken> {
        self.svc.activity_for_binder(b)
    }

    fn hand(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> Result<StatusT, StatusT> {
        let svc = &self.svc;
        let mut a = Args(data);
        let tok_b = a.binder()?;
        let tok = tok_b.as_ref().and_then(|b| self.token(b));
        match code {
            tx::ACTIVITY_IDLE => {
                let _config = a.configuration()?;
                let _stop_profiling = a.boolean()?;
                if let Some(t) = tok {
                    svc.with_state(|st| st.core.0.activity_idle(t));
                }
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::ACTIVITY_STOPPED => {
                // token, state, persistentState, handoffActivityData, description
                let state = a.bundle()?;
                let persistent = a.typed::<rbabi_intent::PersistableBundle>()?;
                let _handoff = a.typed::<HandoffActivityData>().unwrap_or(None);
                if let Some(t) = tok {
                    svc.activity_stopped(t, state, persistent);
                }
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::REPORT_SIZE_CONFIGURATIONS => Ok(reply_with(Ok(()), reply, oneway, |_, _| {})),
            tx::NAVIGATE_UP_TO => {
                let target = a.intent()?;
                let resolved = a.string_or_empty()?;
                let code = a.int()?;
                let result_data = a.intent()?;
                let r = match (tok, target) {
                    (Some(t), Some(target)) => svc.navigate_up_to(t, target, nonempty(&resolved), code, result_data),
                    _ => Ok(false),
                };
                Ok(reply_with(r, reply, oneway, |p, v| p.write_bool(v)))
            }
            tx::FINISH_ACTIVITY => {
                let code = a.int()?;
                let data = match a.intent() {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("rbserver: task: finishActivity (code {code}): the result intent cannot be read: {e:?}");
                        return Err(e);
                    }
                };
                let finish_task = a.int()?;
                let r = match tok {
                    Some(t) => Ok(svc.finish_activity(t, code, data, finish_task)),
                    None => {
                        eprintln!("rbserver: task: finishActivity (code {code}): unknown activity token");
                        Ok(false)
                    }
                };
                Ok(reply_with(r, reply, oneway, |p, v| p.write_bool(v)))
            }
            tx::GET_ACTIVITY_TOKEN_BELOW => {
                let below = tok.and_then(|t| svc.activity_below(t));
                Ok(reply_with(Ok(below), reply, oneway, |p, v| p.write_strong_binder(v.as_ref())))
            }
            tx::GET_CALLING_ACTIVITY => {
                let c = tok.and_then(|t| svc.with_core(|c| c.get_calling_activity(t)));
                Ok(reply_with(Ok(c), reply, oneway, |p, v| {
                    rbbinder::parcelable::write_typed_object(p, v.as_ref().map(comp_to_wire).as_ref())
                }))
            }
            tx::GET_CALLING_PACKAGE => {
                let c = tok.and_then(|t| svc.with_core(|c| c.get_calling_package(t)));
                Ok(reply_with(Ok(c), reply, oneway, |p, v| p.write_string16(v.as_deref())))
            }
            tx::GET_LAUNCHED_FROM_PACKAGE => {
                let c = tok.and_then(|t| svc.with_core(|c| c.get_launched_from_package(t)));
                Ok(reply_with(Ok(c), reply, oneway, |p, v| p.write_string16(v.as_deref())))
            }
            tx::GET_ACTIVITY_CALLER_PACKAGE => {
                // (activityToken, callerToken): the package of the activity that produced a result/new intent
                let caller = a.binder()?.and_then(|b| self.token(&b));
                let c = caller.or(tok).and_then(|t| svc.with_core(|c| c.get_launched_from_package(t)));
                Ok(reply_with(Ok(c), reply, oneway, |p, v| p.write_string16(v.as_deref())))
            }
            tx::CONVERT_TO_TRANSLUCENT => {
                let _options = a.bundle()?;
                // `ActivityRecord.setOccludesParent(false)`: the activity below becomes visible
                let ok = tok.map(|t| svc.convert_translucent(t, true)).unwrap_or(false);
                Ok(reply_with(Ok(ok), reply, oneway, |p, v| p.write_bool(v)))
            }
            tx::SHOW_ASSIST_FROM_ACTIVITY => {
                let _args = a.bundle()?;
                Ok(reply_with(Ok(false), reply, oneway, |p, v| p.write_bool(v)))
            }
            tx::START_LOCAL_VOICE_INTERACTION => {
                let _options = a.bundle()?;
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::ENTER_PICTURE_IN_PICTURE_MODE => {
                // (token, PictureInPictureParams): an unreadable or missing `params` is the NPE a null argument throws in Java
                let params = a.typed::<PictureInPictureParams>();
                if let Err(e) = &params {
                    // an icon we cannot read (a `ColorStateList` tint, a hardware bitmap): refuse to enter rather than throw into the app
                    eprintln!("rbsvc-task: enterPictureInPictureMode: unreadable PictureInPictureParams ({e}): not entering");
                    return Ok(reply_with(Ok(false), reply, oneway, |p, v| p.write_bool(v)));
                }
                let r = match (tok, params.ok().flatten()) {
                    (Some(t), Some(p)) => svc.enter_picture_in_picture_mode(t, &p),
                    (None, _) => Err(Status::illegal_state("enterPictureInPictureMode: Can't find activity for token")),
                    (_, None) => Err(Status::null_pointer("enterPictureInPictureMode: null params")),
                };
                Ok(reply_with(r, reply, oneway, |p, v| p.write_bool(v)))
            }
            tx::SET_PICTURE_IN_PICTURE_PARAMS => {
                let params = a.typed::<PictureInPictureParams>();
                if let Err(e) = &params {
                    eprintln!("rbsvc-task: setPictureInPictureParams: unreadable PictureInPictureParams ({e}): ignored");
                    return Ok(reply_with(Ok(()), reply, oneway, |_, _| {}));
                }
                let r = match (tok, params.ok().flatten()) {
                    (Some(t), Some(p)) => svc.set_picture_in_picture_params(t, &p),
                    (None, _) => Err(Status::illegal_state("setPictureInPictureParams: Can't find activity for token")),
                    (_, None) => Err(Status::null_pointer("setPictureInPictureParams: null params")),
                };
                Ok(reply_with(r, reply, oneway, |_, _| {}))
            }
            tx::SET_TASK_DESCRIPTION => {
                // the TaskDescription is the last argument: an undecodable one (bitmap icon) is kept partial
                let t0 = std::time::Instant::now();
                let td = a.typed::<TaskDescription>().unwrap_or(None);
                let t1 = t0.elapsed();
                if let (Some(t), Some(td)) = (tok, td) {
                    svc.set_task_description(t, td);
                }
                if t0.elapsed().as_millis() >= 20 {
                    eprintln!("rbsvc-task: setTaskDescription slow: parse {} ms, apply {} ms", t1.as_millis(), (t0.elapsed() - t1).as_millis());
                }
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::DISMISS_KEYGUARD => {
                // token, IKeyguardDismissCallback (nullable), CharSequence message (nullable): no keyguard, so
                // the dismissal succeeds at once
                let cb = a.binder()?;
                if let Some(cb) = cb {
                    let mut d = Parcel::new();
                    d.write_interface_token("com.android.internal.policy.IKeyguardDismissCallback");
                    let _ = cb.transact(rbbinder::FIRST_CALL_TRANSACTION + 1, &d, FLAG_ONEWAY);
                }
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::REGISTER_REMOTE_ANIMATIONS => Ok(reply_with(Ok(()), reply, oneway, |_, _| {})),
            _ => Ok(rbaidl::rt::unsupported("IActivityClientController (hand)", reply, oneway)),
        }
    }
}

impl Remotable for AccBinder {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if HAND_CODED.iter().any(|(c, _)| *c == code) {
            let oneway = flags & FLAG_ONEWAY != 0;
            if !data.enforce_interface(DESCRIPTOR) {
                return rbaidl::rt::wrong_interface(reply, oneway);
            }
            return match self.hand(code, data, reply, oneway) {
                Ok(s) => s,
                Err(e) => bad_args(e),
            };
        }
        self.stub.on_transact(code, data, reply, flags)
    }
}

pub struct AccImpl {
    svc: TaskService,
}

type R<T> = rbbinder::Result<T>;

impl AccImpl {
    fn tok(&self, b: &SpIBinder) -> Option<ActivityToken> {
        self.svc.activity_for_binder(b)
    }
}

impl IActivityClientController for AccImpl {
    fn activity_idle(&self, token: &SpIBinder, _config: &WireConfig, _stop_profiling: bool) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.with_state(|st| st.core.0.activity_idle(t));
        }
        Ok(())
    }

    fn activity_resumed(&self, token: &SpIBinder, _handle_splash_screen_exit: bool) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.with_state(|st| st.core.0.activity_resumed(t));
        }
        Ok(())
    }

    fn activity_refreshed(&self, _token: &SpIBinder) -> R<()> {
        Ok(())
    }

    fn activity_top_resumed_state_lost(&self, token: &SpIBinder) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.with_state(|st| st.core.0.activity_top_resumed_state_lost(t));
        }
        Ok(())
    }

    fn activity_paused(&self, token: &SpIBinder) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.with_state(|st| st.core.0.activity_paused(t));
        }
        Ok(())
    }

    fn activity_destroyed(&self, token: &SpIBinder) -> R<()> {
        if let Some(t) = self.tok(token) {
            // an `IllegalStateException` of the core (destroyed twice) is logged by Android, not thrown to the app
            let _ = self.svc.with_state(|st| st.core.0.activity_destroyed(t));
        }
        Ok(())
    }

    fn activity_local_relaunch(&self, _token: &SpIBinder) -> R<()> {
        Ok(())
    }

    fn activity_relaunched(&self, token: &SpIBinder) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.with_state(|st| st.core.0.activity_relaunched(t));
        }
        Ok(())
    }

    fn move_activity_task_to_back(&self, token: &SpIBinder, non_root: bool) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.with_state(|st| st.core.0.move_activity_task_to_back(t, non_root))).unwrap_or(false))
    }

    fn should_up_recreate_task(&self, token: &SpIBinder, dest_affinity: &str) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.with_core(|c| c.should_up_recreate_task(t, dest_affinity))).unwrap_or(false))
    }

    fn release_activity_instance(&self, token: &SpIBinder) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.with_state(|st| st.core.0.release_activity_instance(t))).unwrap_or(false))
    }

    fn finish_activity_affinity(&self, token: &SpIBinder) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.with_state(|st| st.core.0.finish_activity_affinity(t))).unwrap_or(false))
    }

    fn finish_sub_activity(&self, token: &SpIBinder, result_who: &str, request_code: i32) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.with_state(|st| st.core.0.finish_sub_activity(t, nonempty(result_who), request_code));
        }
        Ok(())
    }

    fn set_force_send_result_for_media_projection(&self, _token: &SpIBinder) -> R<()> {
        Ok(())
    }

    fn is_top_of_task(&self, token: &SpIBinder) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.with_core(|c| c.is_top_of_task(t))).unwrap_or(false))
    }

    fn will_activity_be_visible(&self, token: &SpIBinder) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.with_core(|c| c.will_activity_be_visible(t))).unwrap_or(false))
    }

    fn get_display_id(&self, _token: &SpIBinder) -> R<i32> {
        Ok(0)
    }

    fn get_task_for_activity(&self, token: &SpIBinder, only_root: bool) -> R<i32> {
        Ok(self.tok(token).map(|t| self.svc.with_core(|c| c.get_task_for_activity(t, only_root))).unwrap_or(rbtask::INVALID_TASK_ID))
    }

    fn get_task_configuration(&self, token: &SpIBinder) -> R<WireConfig> {
        let task = self.tok(token).and_then(|t| self.svc.with_core(|c| c.task_of_activity(t)));
        Ok(self.svc.task_config(task))
    }

    fn get_launched_from_uid(&self, token: &SpIBinder) -> R<i32> {
        Ok(self.tok(token).map(|t| self.svc.with_core(|c| c.get_launched_from_uid(t))).unwrap_or(rbtask::INVALID_UID))
    }

    fn get_activity_caller_uid(&self, activity_token: &SpIBinder, caller_token: &SpIBinder) -> R<i32> {
        let t = self.tok(caller_token).or_else(|| self.tok(activity_token));
        Ok(t.map(|t| self.svc.with_core(|c| c.get_launched_from_uid(t))).unwrap_or(rbtask::INVALID_UID))
    }

    fn check_activity_caller_content_uri_permission(&self, _a: &SpIBinder, _c: &SpIBinder, _uri: &Uri, _mode: i32, _user: i32) -> R<i32> {
        Ok(-1) // PackageManager.PERMISSION_DENIED: no URI grant service here
    }

    fn set_requested_orientation(&self, token: &SpIBinder, requested_orientation: i32) -> R<()> {
        if let Some(t) = self.tok(token) {
            self.svc.set_requested_orientation(t, requested_orientation);
        }
        Ok(())
    }

    fn get_requested_orientation(&self, token: &SpIBinder) -> R<i32> {
        Ok(self.tok(token).map(|t| self.svc.with_core(|c| c.get_requested_orientation(t))).unwrap_or(-1))
    }

    fn convert_from_translucent(&self, token: &SpIBinder) -> R<bool> {
        Ok(self.tok(token).map(|t| self.svc.convert_translucent(t, false)).unwrap_or(false))
    }

    fn is_immersive(&self, _token: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn set_immersive(&self, _token: &SpIBinder, _immersive: bool) -> R<()> {
        Ok(())
    }
    fn is_handoff_enabled(&self, _token: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn is_handoff_full_task_recreation_allowed(&self, _token: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn set_handoff_enabled(&self, _t: &SpIBinder, _e: bool, _a: bool) -> R<()> {
        Ok(())
    }
    fn set_should_dock_big_overlays(&self, t: &SpIBinder, s: bool) -> R<()> {
        if let Some(t) = self.tok(t) {
            self.svc.set_should_dock_big_overlays(t, s);
        }
        Ok(())
    }
    fn toggle_freeform_windowing_mode(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn request_multiwindow_fullscreen(&self, _t: &SpIBinder, _r: i32, _c: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn start_lock_task_mode_by_token(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn stop_lock_task_mode_by_token(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn show_lock_task_escape_message(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn is_root_voice_interaction(&self, _t: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn stop_local_voice_interaction(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_show_when_locked(&self, _t: &SpIBinder, _s: bool) -> R<()> {
        Ok(())
    }
    fn set_inherit_show_when_locked(&self, _t: &SpIBinder, _s: bool) -> R<()> {
        Ok(())
    }
    fn set_turn_screen_on(&self, _t: &SpIBinder, _s: bool) -> R<()> {
        Ok(())
    }
    fn set_allow_cross_uid_activity_switch_from_below(&self, _t: &SpIBinder, _a: bool) -> R<()> {
        Ok(())
    }
    fn report_activity_fully_drawn(&self, _t: &SpIBinder, _r: bool) -> R<()> {
        Ok(())
    }
    fn override_activity_transition(&self, _t: &SpIBinder, _o: bool, _e: i32, _x: i32, _b: i32) -> R<()> {
        Ok(())
    }
    fn clear_override_activity_transition(&self, _t: &SpIBinder, _o: bool) -> R<()> {
        Ok(())
    }
    fn override_pending_transition(&self, _t: &SpIBinder, _p: &str, _e: i32, _x: i32, _b: i32) -> R<()> {
        Ok(())
    }
    fn set_vr_mode(&self, _t: &SpIBinder, _e: bool, _p: &WireComponent) -> R<i32> {
        Ok(0)
    }
    fn set_recents_screenshot_enabled(&self, _t: &SpIBinder, _e: bool) -> R<()> {
        Ok(())
    }
    fn invalidate_home_task_snapshot(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn unregister_remote_animations(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }

    fn on_back_pressed(&self, activity_token: &SpIBinder, callback: &SpIBinder) -> R<()> {
        if let Some(t) = self.tok(activity_token) {
            self.svc.on_back_pressed(t, callback.clone());
        }
        Ok(())
    }

    fn splash_screen_attached(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn enable_task_locale_override(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn is_requested_to_launch_in_task_fragment(&self, _a: &SpIBinder, _t: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn set_activity_record_input_sink_enabled(&self, _a: &SpIBinder, _e: bool) -> R<()> {
        Ok(())
    }
    fn navigate_up_to(&self, _t: &SpIBinder, _target: &WireIntent, _rt: &str, _c: i32, _d: &WireIntent) -> R<bool> {
        Err(Status::unsupported("IActivityClientController.navigateUpTo (hand coded)"))
    }
    fn finish_activity(&self, _t: &SpIBinder, _c: i32, _d: &WireIntent, _f: i32) -> R<bool> {
        Err(Status::unsupported("IActivityClientController.finishActivity (hand coded)"))
    }
    fn convert_to_translucent(&self, _t: &SpIBinder, _o: &Bundle) -> R<bool> {
        Err(Status::unsupported("IActivityClientController.convertToTranslucent (hand coded)"))
    }
}

#[allow(dead_code)]
fn _unused(_: TaskError) {}
