use super::focus::*;
use super::*;

fn fr(id: &str, gain: i32, flags: i32) -> FocusRequest {
    FocusRequest { client_id: id.into(), uid: 10000, package: "p".into(), usage: 1, content_type: 2, gain, flags, sdk: 36 }
}

fn changes(r: &FocusResult) -> Vec<(String, i32)> {
    r.events.iter().map(|e| (e.client_id.clone(), e.change)).collect()
}

#[test]
fn defaults_match_audio_service() {
    let c = AudioCore::new(AudioConfig::default());
    assert_eq!((c.min_volume(stream::MUSIC), c.max_volume(stream::MUSIC), c.stream_volume(stream::MUSIC)), (0, 15, 5));
    assert_eq!((c.min_volume(stream::VOICE_CALL), c.max_volume(stream::VOICE_CALL), c.stream_volume(stream::VOICE_CALL)), (1, 5, 4));
    assert_eq!((c.max_volume(stream::RING), c.stream_volume(stream::RING)), (7, 5));
    assert_eq!((c.max_volume(stream::ALARM), c.min_volume(stream::ALARM), c.stream_volume(stream::ALARM)), (7, 1, 6));
    assert_eq!(c.ringer_mode(), RINGER_NORMAL);
    assert!(!c.is_stream_mute(stream::MUSIC) && !c.master_mute() && !c.mic_mute());
}

#[test]
fn set_volume_clamps_follows_aliases_and_tells_policy_and_host() {
    let mut c = AudioCore::new(AudioConfig::default());
    let fx = c.set_stream_volume(stream::MUSIC, 99, 0);
    assert_eq!(c.stream_volume(stream::MUSIC), 15);
    assert!(fx.contains(&Effect::HostSinkVolume(1.0)));
    assert!(fx.contains(&Effect::VolumeChanged { stream: stream::MUSIC, index: 15, previous: 5 }));
    // the host attenuates once: policy gets full scale for the whole MUSIC group, including the aliases TTS / accessibility / assistant
    for s in [stream::MUSIC, stream::TTS, stream::ACCESSIBILITY, stream::ASSISTANT] {
        assert!(fx.contains(&Effect::PolicyStreamVolume { stream: s, index: c.max_volume(s), muted: false }), "{s}");
    }
    c.set_stream_volume(stream::MUSIC, 3, 0);
    assert_eq!(c.stream_volume(stream::TTS), 3, "aliases read the alias' index");
    // notification aliases ring: setting one moves the other
    c.set_stream_volume(stream::NOTIFICATION, 2, 0);
    assert_eq!(c.stream_volume(stream::RING), 2);
    assert_eq!(c.stream_volume(stream::SYSTEM), 2);
    // lower bound of the voice call stream is 1
    c.set_stream_volume(stream::VOICE_CALL, 0, 0);
    assert_eq!(c.stream_volume(stream::VOICE_CALL), 1);
    // the same index again is not a change
    assert!(c.set_stream_volume(stream::MUSIC, 3, 0).is_empty());
}

#[test]
fn adjust_steps_mutes_and_unmutes() {
    let mut c = AudioCore::new(AudioConfig::default());
    c.adjust_stream_volume(stream::MUSIC, ADJUST_RAISE, 0);
    assert_eq!(c.stream_volume(stream::MUSIC), 6);
    c.adjust_stream_volume(stream::MUSIC, ADJUST_LOWER, 0);
    c.adjust_stream_volume(stream::MUSIC, ADJUST_LOWER, 0);
    assert_eq!(c.stream_volume(stream::MUSIC), 4);
    let fx = c.adjust_stream_volume(stream::MUSIC, ADJUST_MUTE, 0);
    assert!(c.is_stream_mute(stream::MUSIC) && c.stream_volume(stream::MUSIC) == 0, "a muted stream reads 0");
    assert_eq!(c.last_audible_volume(stream::MUSIC), 4);
    assert!(fx.contains(&Effect::HostSinkMute(true)) && fx.contains(&Effect::StreamMuteChanged { stream: stream::MUSIC, muted: true }));
    // raising unmutes
    c.adjust_stream_volume(stream::MUSIC, ADJUST_RAISE, 0);
    assert!(!c.is_stream_mute(stream::MUSIC) && c.stream_volume(stream::MUSIC) == 5);
    c.adjust_stream_volume(stream::MUSIC, ADJUST_TOGGLE_MUTE, 0);
    assert!(c.is_stream_mute(stream::MUSIC));
    c.adjust_stream_volume(stream::MUSIC, ADJUST_TOGGLE_MUTE, 0);
    assert!(!c.is_stream_mute(stream::MUSIC));
    // bounds
    for _ in 0..40 {
        c.adjust_stream_volume(stream::MUSIC, ADJUST_RAISE, 0);
    }
    assert_eq!(c.stream_volume(stream::MUSIC), 15);
    for _ in 0..40 {
        c.adjust_stream_volume(stream::ALARM, ADJUST_LOWER, 0);
    }
    assert_eq!(c.stream_volume(stream::ALARM), 1, "alarm never goes below 1");
}

#[test]
fn host_volume_is_the_music_volume_in_both_directions_without_echo() {
    let mut c = AudioCore::new(AudioConfig::default());
    // the shell's volume key moved the host to 40%: 6 of 15
    let fx = c.on_host_sink(0.4, false);
    assert_eq!(c.stream_volume(stream::MUSIC), 6);
    assert!(fx.contains(&Effect::VolumeChanged { stream: stream::MUSIC, index: 6, previous: 5 }));
    assert!(!fx.iter().any(|e| matches!(e, Effect::HostSinkVolume(_) | Effect::HostSinkMute(_))), "no echo to the host");
    // the same state again: nothing happens
    assert!(c.on_host_sink(0.4, false).is_empty());
    // the host got muted
    let fx = c.on_host_sink(0.4, true);
    assert!(c.is_stream_mute(stream::MUSIC));
    assert!(fx.contains(&Effect::StreamMuteChanged { stream: stream::MUSIC, muted: true }));
    // an app sets 9: the host is told 9/15 and unmuted
    let fx = c.set_stream_volume(stream::MUSIC, 9, 0);
    assert!(fx.contains(&Effect::HostSinkVolume(9.0 / 15.0)) && fx.contains(&Effect::HostSinkMute(false)));
    // 100% / 0%
    c.on_host_sink(1.0, false);
    assert_eq!(c.stream_volume(stream::MUSIC), 15);
    c.on_host_sink(0.0, false);
    assert_eq!(c.stream_volume(stream::MUSIC), 0);
    // a round trip stays put for every index
    for i in 0..=15 {
        let fx = c.set_stream_volume(stream::MUSIC, i, 0);
        let v = fx.iter().find_map(|e| if let Effect::HostSinkVolume(v) = e { Some(*v) } else { None });
        if let Some(v) = v {
            c.on_host_sink(v, false);
        }
        assert_eq!(c.stream_volume(stream::MUSIC), i);
    }
}

#[test]
fn without_host_following_the_music_stream_is_attenuated_by_policy() {
    let mut c = AudioCore::new(AudioConfig { music_follows_host: false });
    let fx = c.set_stream_volume(stream::MUSIC, 7, 0);
    assert!(!fx.iter().any(|e| matches!(e, Effect::HostSinkVolume(_))));
    assert!(fx.contains(&Effect::PolicyStreamVolume { stream: stream::MUSIC, index: 7, muted: false }));
    assert!(c.on_host_sink(0.1, false).is_empty());
}

#[test]
fn ringer_mode_mutes_the_streams_it_affects_and_the_flag_allows_leaving_it() {
    let mut c = AudioCore::new(AudioConfig::default());
    let fx = c.set_ringer_mode_external(RINGER_SILENT);
    assert!(fx.contains(&Effect::RingerModeChanged(RINGER_SILENT)));
    assert!(c.is_stream_mute(stream::RING) && c.is_stream_mute(stream::NOTIFICATION) && c.is_stream_mute(stream::SYSTEM));
    assert!(!c.is_stream_mute(stream::MUSIC) && !c.is_stream_mute(stream::ALARM));
    assert_eq!(c.stream_volume(stream::RING), 0);
    assert!(fx.iter().any(|e| matches!(e, Effect::PolicyStreamVolume { stream: 2, muted: true, .. })));
    assert!(c.set_ringer_mode_external(RINGER_SILENT).is_empty());
    assert!(c.set_ringer_mode_external(9).is_empty(), "invalid mode ignored");
    // raising the ring volume without the flag does nothing, with it ringing resumes
    c.adjust_stream_volume(stream::RING, ADJUST_RAISE, 0);
    assert_eq!(c.ringer_mode(), RINGER_SILENT);
    c.adjust_stream_volume(stream::RING, ADJUST_RAISE, FLAG_ALLOW_RINGER_MODES);
    assert_eq!(c.ringer_mode(), RINGER_NORMAL);
    assert!(c.stream_volume(stream::RING) >= 1);
    // lowering to 0 with the flag goes to vibrate
    c.set_stream_volume(stream::RING, 1, 0);
    c.adjust_stream_volume(stream::RING, ADJUST_LOWER, FLAG_ALLOW_RINGER_MODES);
    assert_eq!(c.ringer_mode(), RINGER_VIBRATE);
}

#[test]
fn mode_belongs_to_its_client_and_returns_to_normal_when_it_dies() {
    let mut c = AudioCore::new(AudioConfig::default());
    assert_eq!(c.set_mode(MODE_IN_COMMUNICATION, "voip"), vec![Effect::ModeChanged(3)]);
    assert!(c.set_mode(MODE_NORMAL, "other").is_empty(), "somebody else cannot reset it");
    assert_eq!(c.mode(), MODE_IN_COMMUNICATION);
    assert_eq!(c.set_mode(MODE_NORMAL, "voip"), vec![Effect::ModeChanged(0)]);
    c.set_mode(MODE_IN_CALL, "dialer");
    let fx = c.client_died("dialer");
    assert_eq!(c.mode(), MODE_NORMAL);
    assert!(fx.contains(&Effect::ModeChanged(0)));
    assert!(c.set_mode(77, "x").is_empty());
}

#[test]
fn mic_and_master_mute_with_host_effects() {
    let mut c = AudioCore::new(AudioConfig::default());
    assert_eq!(c.set_mic_mute(true), vec![Effect::MicMuteChanged(true), Effect::HostSourceMute(true)]);
    assert!(c.set_mic_mute(true).is_empty());
    assert!(c.mic_mute());
    let fx = c.set_master_mute(true);
    assert!(fx.contains(&Effect::MasterMuteChanged(true)) && fx.contains(&Effect::HostSinkMute(true)));
    assert!(c.is_stream_mute(stream::ALARM), "master mute mutes every stream");
    assert_eq!(c.stream_volume(stream::ALARM), 6, "but the index stays");
}

#[test]
fn state_round_trips_through_text() {
    let mut c = AudioCore::new(AudioConfig::default());
    c.set_stream_volume(stream::ALARM, 3, 0);
    c.set_stream_volume(stream::RING, 2, 0);
    c.set_ringer_mode_external(RINGER_VIBRATE);
    c.set_mic_mute(true);
    let text = c.save();
    assert!(!text.contains("stream.3="), "the music index is the host's, not saved");
    let mut d = AudioCore::new(AudioConfig::default());
    d.load(&text);
    assert_eq!((d.last_audible_volume(stream::ALARM), d.last_audible_volume(stream::RING), d.ringer_mode(), d.mic_mute()), (3, 2, RINGER_VIBRATE, true));
    d.load("garbage\nstream.4=999\nringer=7\n");
    assert_eq!(d.last_audible_volume(stream::ALARM), 7, "clamped");
    assert_eq!(d.ringer_mode(), RINGER_VIBRATE, "invalid ringer ignored");
}

#[test]
fn players_and_recorders_are_tracked() {
    let mut c = AudioCore::new(AudioConfig::default());
    let p = c.track_player(10001, 100, "game", 3, 1, 2, 5);
    let q = c.track_player(10002, 101, "alarm", 3, 4, 4, 6);
    assert_ne!(p, q);
    assert!(!c.is_music_active());
    assert!(c.player_event(p, 2));
    assert!(c.is_music_active());
    c.player_event(p, 3);
    assert!(!c.is_music_active(), "paused");
    c.player_event(q, 2);
    assert!(!c.is_music_active(), "an alarm is not music");
    c.player_attributes(q, 1, 2);
    assert!(c.is_music_active());
    c.release_player(q);
    assert!(!c.is_music_active() && c.players().len() == 1);
    assert!(!c.player_event(999, 2));
    let r = c.track_recorder(10003, 102);
    assert!(c.active_recorders().is_empty());
    c.recorder_event(r, 0);
    assert_eq!(c.active_recorders().len(), 1);
    c.recorder_event(r, 1);
    assert!(c.active_recorders().is_empty());
    c.recorder_event(r, 0);
    c.uid_died(10003);
    assert!(c.active_recorders().is_empty());
    assert_eq!(usage_stream(1), stream::MUSIC);
    assert_eq!(usage_stream(4), stream::ALARM);
    assert_eq!(usage_stream(5), stream::NOTIFICATION);
    assert_eq!(usage_stream(6), stream::RING);
}

#[test]
fn focus_gain_takes_it_from_the_owner_for_good() {
    let mut f = FocusControl::new();
    assert_eq!(f.request(fr("a", GAIN, 0), false), FocusResult { status: REQUEST_GRANTED, events: vec![] });
    let r = f.request(fr("b", GAIN, 0), false);
    assert_eq!((r.status, changes(&r)), (REQUEST_GRANTED, vec![("a".into(), LOSS)]));
    assert_eq!(f.stack().len(), 1, "a lost for good and left the stack");
    assert!(f.has_focus("b") && f.current_focus() == GAIN);
    // a abandoning later is a no-op
    assert!(f.abandon("a").1.is_empty());
}

#[test]
fn transient_loss_is_given_back_when_the_transient_owner_leaves() {
    let mut f = FocusControl::new();
    f.request(fr("music", GAIN, 0), false);
    let r = f.request(fr("nav", GAIN_TRANSIENT_MAY_DUCK, 0), false);
    assert_eq!(changes(&r), vec![("music".into(), LOSS_TRANSIENT_CAN_DUCK)]);
    let (_, ev) = f.abandon("nav");
    assert_eq!(ev, vec![FocusEvent { client_id: "music".into(), change: GAIN }]);
    assert!(f.has_focus("music"));
    // abandoning again tells nobody
    assert!(f.abandon("nav").1.is_empty());
    // a client that never lost anything gets no GAIN callback when it becomes top again
    f.request(fr("x", GAIN_TRANSIENT, 0), false);
    f.request(fr("y", GAIN_TRANSIENT, 0), false);
    assert!(f.abandon("y").1.iter().any(|e| e.client_id == "x" && e.change == GAIN), "x lost transiently to y");
    assert!(f.abandon("x").1.iter().all(|e| e.client_id != "x"));
}

#[test]
fn ducking_is_a_pause_for_clients_that_asked_for_it_and_exclusive_never_ducks() {
    let mut f = FocusControl::new();
    f.request(fr("podcast", GAIN, FLAG_PAUSES_ON_DUCKABLE_LOSS), false);
    f.request(fr("music", GAIN, 0), false); // replaces podcast permanently...
    let mut f = FocusControl::new();
    f.request(fr("podcast", GAIN, FLAG_PAUSES_ON_DUCKABLE_LOSS), false);
    let r = f.request(fr("nav", GAIN_TRANSIENT_MAY_DUCK, 0), false);
    assert_eq!(changes(&r), vec![("podcast".into(), LOSS_TRANSIENT)], "paused, not ducked");
    let mut f = FocusControl::new();
    f.request(fr("music", GAIN, 0), false);
    let r = f.request(fr("call", GAIN_TRANSIENT_EXCLUSIVE, 0), false);
    assert_eq!(changes(&r), vec![("music".into(), LOSS_TRANSIENT)]);
    // a loss that was already transient stays transient under a duck request; a permanent loss is never softened
    let mut f = FocusControl::new();
    f.request(fr("a", GAIN, 0), false);
    f.request(fr("b", GAIN_TRANSIENT, 0), false);
    let r = f.request(fr("c", GAIN_TRANSIENT_MAY_DUCK, 0), false);
    assert_eq!(changes(&r), vec![("b".into(), LOSS_TRANSIENT_CAN_DUCK)], "b was owner (no loss yet): duck");
    assert_eq!(f.stack().iter().find(|e| e.0 == "a").unwrap().3, LOSS_TRANSIENT, "a keeps its transient loss");
}

#[test]
fn same_client_rerequest_and_invalid_requests() {
    let mut f = FocusControl::new();
    f.request(fr("a", GAIN, 0), false);
    // the identical request again: granted, nothing happens
    assert_eq!(f.request(fr("a", GAIN, 0), false), FocusResult { status: REQUEST_GRANTED, events: vec![] });
    assert_eq!(f.stack().len(), 1);
    // a different duration from the same client replaces its own entry silently
    let r = f.request(fr("a", GAIN_TRANSIENT, 0), false);
    assert!(r.events.is_empty() && f.stack().len() == 1 && f.current_focus() == GAIN_TRANSIENT);
    assert_eq!(f.request(fr("b", 9, 0), false).status, REQUEST_FAILED);
    assert_eq!(f.request(fr("b", GAIN, 0), true).status, REQUEST_FAILED, "a call is going on");
}

#[test]
fn a_lock_delays_or_refuses_and_the_delayed_request_is_granted_when_it_ends() {
    let mut f = FocusControl::new();
    f.request(fr("call", GAIN_TRANSIENT, FLAG_LOCK), false);
    assert_eq!(f.request(fr("m", GAIN, 0), false).status, REQUEST_FAILED);
    assert_eq!(f.request(fr("m", GAIN, FLAG_DELAY_OK), false).status, REQUEST_DELAYED);
    assert!(f.has_focus("call"));
    let (_, ev) = f.abandon("call");
    assert_eq!(ev, vec![FocusEvent { client_id: "m".into(), change: GAIN }]);
    assert!(f.has_focus("m"));
}

#[test]
fn a_dead_client_is_removed_and_the_one_below_regains() {
    let mut c = AudioCore::new(AudioConfig::default());
    c.focus.request(fr("music", GAIN, 0), false);
    c.focus.request(fr("game", GAIN_TRANSIENT, 0), false);
    let fx = c.client_died("game");
    assert_eq!(fx, vec![Effect::Focus(FocusEvent { client_id: "music".into(), change: GAIN })]);
    assert!(c.focus.has_focus("music"));
}
