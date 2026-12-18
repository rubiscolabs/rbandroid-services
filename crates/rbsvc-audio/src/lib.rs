//! `rbsvc-audio`: the functional core of Android's `AudioService` (`frameworks/base/services/core/java/com/android/server/audio`), the part an
//! app can observe: stream volumes and mutes, the ringer mode, the audio mode, microphone / master mute, audio focus (`MediaFocusControl`),
//! tracked players and recorders, and the link to the HOST's volume. No binder, no threads, no clock: every call returns the [`Effect`]s the
//! adapter (`rbserver::audioface`) has to carry out (broadcasts, host volume writes, focus callbacks).
//!
//! Where it differs from the real service ON PURPOSE (docs/core/audio.md):
//! * the MUSIC group (MUSIC, TTS, ACCESSIBILITY, ASSISTANT) IS the host's output volume: the index is `round(host * max)`, setting it writes
//!   the host's default sink (`Effect::HostSinkVolume`), and audio policy always gets full scale for it (the host attenuates once);
//! * a single output route (the host's default sink): no per-device volume tables, no Bluetooth / HDMI absolute volume;
//! * no telephony: `VOICE_CALL` volume exists, nothing changes the mode by itself.

use std::collections::{BTreeMap, HashMap};

pub mod focus;

pub use focus::{FocusChange, FocusControl, FocusEvent, FocusRequest, FocusResult};

/// `AudioSystem.STREAM_*`.
pub mod stream {
    pub const VOICE_CALL: i32 = 0;
    pub const SYSTEM: i32 = 1;
    pub const RING: i32 = 2;
    pub const MUSIC: i32 = 3;
    pub const ALARM: i32 = 4;
    pub const NOTIFICATION: i32 = 5;
    pub const BLUETOOTH_SCO: i32 = 6;
    pub const SYSTEM_ENFORCED: i32 = 7;
    pub const DTMF: i32 = 8;
    pub const TTS: i32 = 9;
    pub const ACCESSIBILITY: i32 = 10;
    pub const ASSISTANT: i32 = 11;
    pub const COUNT: usize = 12;
}

/// `AudioManager.RINGER_MODE_*`.
pub const RINGER_SILENT: i32 = 0;
pub const RINGER_VIBRATE: i32 = 1;
pub const RINGER_NORMAL: i32 = 2;

/// `AudioManager.ADJUST_*`.
pub const ADJUST_LOWER: i32 = -1;
pub const ADJUST_SAME: i32 = 0;
pub const ADJUST_RAISE: i32 = 1;
pub const ADJUST_MUTE: i32 = -100;
pub const ADJUST_UNMUTE: i32 = 100;
pub const ADJUST_TOGGLE_MUTE: i32 = 101;

/// `AudioManager.MODE_*`.
pub const MODE_NORMAL: i32 = 0;
pub const MODE_RINGTONE: i32 = 1;
pub const MODE_IN_CALL: i32 = 2;
pub const MODE_IN_COMMUNICATION: i32 = 3;
pub const MODE_CALL_SCREENING: i32 = 4;

/// `AudioManager.FLAG_*` (the ones that matter here).
pub const FLAG_SHOW_UI: i32 = 1;
pub const FLAG_ALLOW_RINGER_MODES: i32 = 2;
pub const FLAG_PLAY_SOUND: i32 = 4;

/// `AudioService.MAX_STREAM_VOLUME` / `MIN_STREAM_VOLUME` / `AudioSystem.DEFAULT_STREAM_VOLUME` and `STREAM_VOLUME_ALIAS_DEFAULT`.
const MAX: [i32; stream::COUNT] = [5, 7, 7, 15, 7, 7, 15, 7, 15, 15, 15, 15];
const MIN: [i32; stream::COUNT] = [1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1];
const DEFAULT: [i32; stream::COUNT] = [4, 7, 5, 5, 6, 5, 7, 7, 11, 11, 11, 5];
const ALIAS: [i32; stream::COUNT] = [0, 2, 2, 3, 4, 2, 0, 2, 2, 3, 3, 3];
/// `mRingerModeAffectedStreams`: RING, NOTIFICATION, SYSTEM, SYSTEM_ENFORCED, DTMF
const RINGER_AFFECTED: [bool; stream::COUNT] = [false, true, true, false, false, true, false, true, true, false, false, false];

pub fn is_valid_stream(s: i32) -> bool {
    (0..stream::COUNT as i32).contains(&s)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// `VOLUME_CHANGED_ACTION` (+ the UI): the volume index of `stream` (not the alias) changed
    VolumeChanged { stream: i32, index: i32, previous: i32 },
    /// `STREAM_MUTE_CHANGED_ACTION`
    StreamMuteChanged { stream: i32, muted: bool },
    /// `RINGER_MODE_CHANGED_ACTION` (sticky) with the EXTERNAL mode
    RingerModeChanged(i32),
    /// `MASTER_MUTE_CHANGED_ACTION`
    MasterMuteChanged(bool),
    /// `ACTION_MICROPHONE_MUTE_CHANGED`
    MicMuteChanged(bool),
    ModeChanged(i32),
    SpeakerphoneChanged(bool),
    /// write the host's default output volume (0..1) / mute
    HostSinkVolume(f32),
    HostSinkMute(bool),
    HostSourceMute(bool),
    /// what audio policy should be told for a stream (`AudioSystem.setStreamVolumeIndex`): the index AUDIO POLICY applies and its mute
    PolicyStreamVolume { stream: i32, index: i32, muted: bool },
    /// persist the state (stream indexes, ringer mode...)
    Persist,
    /// a focus callback for a client (`IAudioFocusDispatcher.dispatchAudioFocusChange`)
    Focus(FocusEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerState {
    Unknown,
    Started,
    Paused,
    Stopped,
    Idle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Player {
    pub piid: i32,
    pub uid: i32,
    pub pid: i32,
    pub player_type: i32,
    pub usage: i32,
    pub content_type: i32,
    pub session_id: i32,
    pub state: PlayerState,
    pub package: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Recorder {
    pub riid: i32,
    pub uid: i32,
    pub pid: i32,
    pub started: bool,
}

/// `AudioPlaybackConfiguration.PLAYER_STATE_*` as the player reports it through `playerEvent`.
pub fn player_state_of(event: i32) -> PlayerState {
    match event {
        0 => PlayerState::Idle,
        1 => PlayerState::Idle, // PLAYER_STATE_IDLE = 1
        2 => PlayerState::Started,
        3 => PlayerState::Paused,
        4 => PlayerState::Stopped,
        _ => PlayerState::Unknown,
    }
}

#[derive(Debug, Clone)]
struct Stream {
    index: i32,
    muted: bool,
}

#[derive(Debug, Clone)]
pub struct AudioConfig {
    /// the MUSIC group follows the host's default sink volume (default true)
    pub music_follows_host: bool,
}

impl Default for AudioConfig {
    fn default() -> AudioConfig {
        AudioConfig { music_follows_host: true }
    }
}

pub struct AudioCore {
    cfg: AudioConfig,
    streams: [Stream; stream::COUNT],
    ringer_mode: i32,
    mode: i32,
    mode_owner: Option<String>,
    master_mute: bool,
    mic_mute: bool,
    speakerphone: bool,
    /// the last host sink state we heard / wrote (volume 0..1, muted)
    host: Option<(f32, bool)>,
    pub focus: FocusControl,
    players: BTreeMap<i32, Player>,
    recorders: BTreeMap<i32, Recorder>,
    next_piid: i32,
    next_riid: i32,
}

impl AudioCore {
    pub fn new(cfg: AudioConfig) -> AudioCore {
        let streams = std::array::from_fn(|i| Stream { index: DEFAULT[i].clamp(MIN[i], MAX[i]), muted: false });
        AudioCore {
            cfg,
            streams,
            ringer_mode: RINGER_NORMAL,
            mode: MODE_NORMAL,
            mode_owner: None,
            master_mute: false,
            mic_mute: false,
            speakerphone: false,
            host: None,
            focus: FocusControl::new(),
            players: BTreeMap::new(),
            recorders: BTreeMap::new(),
            next_piid: 1,
            next_riid: 1,
        }
    }

    // ------------------------------------------------------------------------------------------------------------------------------
    // volumes
    // ------------------------------------------------------------------------------------------------------------------------------

    pub fn max_volume(&self, s: i32) -> i32 {
        MAX[s as usize]
    }

    pub fn min_volume(&self, s: i32) -> i32 {
        MIN[s as usize]
    }

    fn alias(&self, s: i32) -> i32 {
        ALIAS[s as usize]
    }

    fn follows_host(&self, s: i32) -> bool {
        self.cfg.music_follows_host && self.alias(s) == stream::MUSIC
    }

    /// `AudioService.rescaleIndex`.
    fn rescale(index: i32, src_max: i32, dst_max: i32) -> i32 {
        (index * dst_max + src_max / 2) / src_max.max(1)
    }

    /// Is the stream muted for the user right now: its own mute, the ringer mode for the streams it affects, the master mute.
    pub fn is_stream_mute(&self, s: i32) -> bool {
        let a = self.alias(s) as usize;
        self.streams[a].muted || self.ringer_muted(s) || self.master_mute
    }

    fn ringer_muted(&self, s: i32) -> bool {
        RINGER_AFFECTED[s as usize] && self.ringer_mode != RINGER_NORMAL
    }

    /// `AudioManager.getStreamVolume`: 0 for a muted stream (by convention).
    pub fn stream_volume(&self, s: i32) -> i32 {
        let a = self.alias(s);
        if self.streams[a as usize].muted || self.ringer_muted(s) {
            return 0;
        }
        AudioCore::rescale(self.streams[a as usize].index, MAX[a as usize], MAX[s as usize]).clamp(MIN[s as usize].min(self.streams[a as usize].index), MAX[s as usize])
    }

    /// `getLastAudibleStreamVolume`: the index ignoring mutes.
    pub fn last_audible_volume(&self, s: i32) -> i32 {
        let a = self.alias(s) as usize;
        AudioCore::rescale(self.streams[a].index, MAX[a], MAX[s as usize])
    }

    /// `setStreamVolume`: `index` is in the units of `s`. Returns the effects.
    pub fn set_stream_volume(&mut self, s: i32, index: i32, flags: i32) -> Vec<Effect> {
        let a = self.alias(s);
        let au = a as usize;
        let idx_alias = AudioCore::rescale(index, MAX[s as usize], MAX[au]).clamp(MIN[au], MAX[au]);
        let mut fx = vec![];
        // a ringer-affected stream set above its floor leaves silent / vibrate (and the reverse needs FLAG_ALLOW_RINGER_MODES, like the real service)
        if RINGER_AFFECTED[s as usize] && self.ringer_mode != RINGER_NORMAL && idx_alias > 0 && flags & FLAG_ALLOW_RINGER_MODES != 0 {
            fx.extend(self.set_ringer_mode_external(RINGER_NORMAL));
        }
        let prev = self.streams[au].index;
        let was_muted = self.streams[au].muted;
        self.streams[au].index = idx_alias;
        if self.streams[au].muted && idx_alias > 0 {
            self.streams[au].muted = false;
        }
        if prev != idx_alias || was_muted != self.streams[au].muted {
            fx.push(Effect::VolumeChanged { stream: s, index: idx_alias, previous: prev });
            if was_muted && !self.streams[au].muted {
                fx.push(Effect::StreamMuteChanged { stream: s, muted: false });
            }
            fx.extend(self.policy_and_host(a));
            fx.push(Effect::Persist);
        }
        fx
    }

    /// `adjustStreamVolume(stream, direction, flags)`.
    pub fn adjust_stream_volume(&mut self, s: i32, direction: i32, flags: i32) -> Vec<Effect> {
        let a = self.alias(s);
        let au = a as usize;
        let mut fx = vec![];
        match direction {
            ADJUST_MUTE | ADJUST_UNMUTE | ADJUST_TOGGLE_MUTE => {
                let want = match direction {
                    ADJUST_MUTE => true,
                    ADJUST_UNMUTE => false,
                    _ => !self.streams[au].muted,
                };
                if self.streams[au].muted != want {
                    self.streams[au].muted = want;
                    fx.push(Effect::StreamMuteChanged { stream: s, muted: want });
                    fx.extend(self.policy_and_host(a));
                }
            }
            ADJUST_RAISE | ADJUST_LOWER => {
                let step = if direction > 0 { 1 } else { -1 };
                // from silent / vibrate, raising a ringer stream with FLAG_ALLOW_RINGER_MODES walks back to normal ringing at the lowest step
                if RINGER_AFFECTED[s as usize] && self.ringer_mode != RINGER_NORMAL {
                    if direction > 0 && flags & FLAG_ALLOW_RINGER_MODES != 0 {
                        fx.extend(self.set_ringer_mode_external(RINGER_NORMAL));
                        if self.streams[au].index == 0 {
                            fx.extend(self.set_stream_volume(s, AudioCore::rescale(1, MAX[au], MAX[s as usize]).max(1), 0));
                        }
                    }
                    return fx;
                }
                if self.streams[au].muted && direction > 0 {
                    self.streams[au].muted = false;
                    fx.push(Effect::StreamMuteChanged { stream: s, muted: false });
                }
                let prev = self.streams[au].index;
                let next = (prev + step).clamp(MIN[au], MAX[au]);
                // lowering a ringer stream to 0 with FLAG_ALLOW_RINGER_MODES goes to vibrate (the real service's policy for a phone)
                if RINGER_AFFECTED[s as usize] && next == 0 && prev > 0 && direction < 0 && flags & FLAG_ALLOW_RINGER_MODES != 0 {
                    self.streams[au].index = 0;
                    fx.push(Effect::VolumeChanged { stream: s, index: 0, previous: prev });
                    fx.extend(self.set_ringer_mode_external(RINGER_VIBRATE));
                    fx.extend(self.policy_and_host(a));
                    fx.push(Effect::Persist);
                    return fx;
                }
                if next != prev {
                    self.streams[au].index = next;
                    fx.push(Effect::VolumeChanged { stream: s, index: next, previous: prev });
                }
                fx.extend(self.policy_and_host(a));
                if next != prev {
                    fx.push(Effect::Persist);
                }
            }
            _ => {}
        }
        fx
    }

    /// What audio policy and the host are told after the alias stream `a` changed.
    fn policy_and_host(&self, a: i32) -> Vec<Effect> {
        let au = a as usize;
        let mut fx = vec![];
        let muted = self.streams[au].muted;
        // every stream that aliases `a` gets the same treatment
        for s in 0..stream::COUNT as i32 {
            if self.alias(s) != a {
                continue;
            }
            let (idx, m) = if self.follows_host(s) {
                // the host attenuates: policy plays full scale unless muted
                (MAX[s as usize], muted || self.master_mute)
            } else {
                (AudioCore::rescale(self.streams[au].index, MAX[au], MAX[s as usize]), muted || self.ringer_muted(s) || self.master_mute)
            };
            fx.push(Effect::PolicyStreamVolume { stream: s, index: idx, muted: m });
        }
        if self.follows_host(a) {
            fx.push(Effect::HostSinkVolume(self.streams[au].index as f32 / MAX[au] as f32));
            fx.push(Effect::HostSinkMute(muted));
        }
        fx
    }

    /// What audio policy must be told when the service starts (`AudioService.onSystemReady` -> `initStreamVolume` / `setStreamVolumeIndex`):
    /// the (min, max) of every stream, and each stream's index.
    pub fn startup_effects(&self) -> Vec<Effect> {
        let mut fx = vec![];
        for a in 0..stream::COUNT as i32 {
            fx.extend(self.policy_and_host(a).into_iter().filter(|e| matches!(e, Effect::PolicyStreamVolume { .. })));
        }
        fx
    }

    /// The host's default sink changed (the shell's volume keys, another app, `wpctl`): the MUSIC group follows. No `Host*` effect comes back
    /// (that would be an echo).
    pub fn on_host_sink(&mut self, volume: f32, muted: bool) -> Vec<Effect> {
        let prev_host = self.host.replace((volume, muted));
        if !self.cfg.music_follows_host {
            return vec![];
        }
        let m = stream::MUSIC as usize;
        let idx = ((volume.clamp(0.0, 1.0) * MAX[m] as f32).round() as i32).clamp(MIN[m], MAX[m]);
        let mut fx = vec![];
        let prev = self.streams[m].index;
        if prev != idx {
            self.streams[m].index = idx;
            fx.push(Effect::VolumeChanged { stream: stream::MUSIC, index: idx, previous: prev });
        }
        if self.streams[m].muted != muted {
            self.streams[m].muted = muted;
            fx.push(Effect::StreamMuteChanged { stream: stream::MUSIC, muted });
        }
        if prev_host.is_none() || !fx.is_empty() {
            for s in 0..stream::COUNT as i32 {
                if self.alias(s) == stream::MUSIC {
                    fx.push(Effect::PolicyStreamVolume { stream: s, index: MAX[s as usize], muted: muted || self.master_mute });
                }
            }
        }
        fx
    }

    pub fn host_sink(&self) -> Option<(f32, bool)> {
        self.host
    }

    // ------------------------------------------------------------------------------------------------------------------------------
    // ringer mode, mode, mutes
    // ------------------------------------------------------------------------------------------------------------------------------

    pub fn ringer_mode(&self) -> i32 {
        self.ringer_mode
    }

    pub fn is_valid_ringer_mode(m: i32) -> bool {
        (RINGER_SILENT..=RINGER_NORMAL).contains(&m)
    }

    /// `setRingerModeExternal` / `Internal`: no Do Not Disturb policy here, so both are the same.
    pub fn set_ringer_mode_external(&mut self, mode: i32) -> Vec<Effect> {
        if !AudioCore::is_valid_ringer_mode(mode) || mode == self.ringer_mode {
            return vec![];
        }
        self.ringer_mode = mode;
        let mut fx = vec![Effect::RingerModeChanged(mode)];
        // the streams a ringer mode affects follow it into audio policy
        for a in [stream::RING, stream::NOTIFICATION, stream::SYSTEM] {
            for e in self.policy_and_host(self.alias(a)) {
                if matches!(e, Effect::PolicyStreamVolume { .. }) {
                    fx.push(e);
                }
            }
        }
        fx.push(Effect::Persist);
        fx
    }

    pub fn mode(&self) -> i32 {
        self.mode
    }

    /// `setMode(mode, cb, pkg)`: the client that set it owns it (`SetModeDeathHandler`); a normal-mode request by the owner releases it.
    pub fn set_mode(&mut self, mode: i32, client: &str) -> Vec<Effect> {
        if !(MODE_NORMAL..=MODE_CALL_SCREENING).contains(&mode) {
            return vec![];
        }
        if mode == MODE_NORMAL {
            if self.mode_owner.as_deref() != Some(client) {
                return vec![];
            }
            self.mode_owner = None;
        } else {
            self.mode_owner = Some(client.to_string());
        }
        if mode == self.mode {
            return vec![];
        }
        self.mode = mode;
        vec![Effect::ModeChanged(mode)]
    }

    /// The owner of the mode died: back to normal.
    pub fn client_died(&mut self, client: &str) -> Vec<Effect> {
        let mut fx = self.focus.remove_client(client).into_iter().map(Effect::Focus).collect::<Vec<_>>();
        if self.mode_owner.as_deref() == Some(client) {
            self.mode_owner = None;
            if self.mode != MODE_NORMAL {
                self.mode = MODE_NORMAL;
                fx.push(Effect::ModeChanged(MODE_NORMAL));
            }
        }
        fx
    }

    pub fn master_mute(&self) -> bool {
        self.master_mute
    }

    pub fn set_master_mute(&mut self, mute: bool) -> Vec<Effect> {
        if mute == self.master_mute {
            return vec![];
        }
        self.master_mute = mute;
        let mut fx = vec![Effect::MasterMuteChanged(mute), Effect::HostSinkMute(mute || self.streams[stream::MUSIC as usize].muted)];
        for a in 0..stream::COUNT as i32 {
            if self.alias(a) == a {
                fx.extend(self.policy_and_host(a).into_iter().filter(|e| matches!(e, Effect::PolicyStreamVolume { .. })));
            }
        }
        fx
    }

    pub fn mic_mute(&self) -> bool {
        self.mic_mute
    }

    pub fn set_mic_mute(&mut self, mute: bool) -> Vec<Effect> {
        if mute == self.mic_mute {
            return vec![];
        }
        self.mic_mute = mute;
        vec![Effect::MicMuteChanged(mute), Effect::HostSourceMute(mute)]
    }

    pub fn speakerphone(&self) -> bool {
        self.speakerphone
    }

    pub fn set_speakerphone(&mut self, on: bool) -> Vec<Effect> {
        if on == self.speakerphone {
            return vec![];
        }
        self.speakerphone = on;
        vec![Effect::SpeakerphoneChanged(on)]
    }

    // ------------------------------------------------------------------------------------------------------------------------------
    // players and recorders (`AudioPlaybackMonitor`, `RecordingActivityMonitor`)
    // ------------------------------------------------------------------------------------------------------------------------------

    pub fn track_player(&mut self, uid: i32, pid: i32, package: &str, player_type: i32, usage: i32, content_type: i32, session_id: i32) -> i32 {
        let piid = self.next_piid;
        self.next_piid += 1;
        self.players.insert(piid, Player { piid, uid, pid, player_type, usage, content_type, session_id, state: PlayerState::Idle, package: package.into() });
        piid
    }

    pub fn player_event(&mut self, piid: i32, event: i32) -> bool {
        match self.players.get_mut(&piid) {
            Some(p) => {
                p.state = player_state_of(event);
                true
            }
            None => false,
        }
    }

    pub fn player_attributes(&mut self, piid: i32, usage: i32, content_type: i32) {
        if let Some(p) = self.players.get_mut(&piid) {
            p.usage = usage;
            p.content_type = content_type;
        }
    }

    pub fn release_player(&mut self, piid: i32) {
        self.players.remove(&piid);
    }

    /// `AudioManager.isMusicActive` / `isStreamActive(MUSIC)`: a started player whose usage plays on the music stream (media, game, unknown,
    /// assistant, assistance accessibility...: everything that is not an alarm / ring / notification / voice call usage).
    pub fn is_music_active(&self) -> bool {
        self.players.values().any(|p| p.state == PlayerState::Started && usage_stream(p.usage) == stream::MUSIC)
    }

    pub fn active_players(&self) -> Vec<&Player> {
        self.players.values().filter(|p| p.state == PlayerState::Started).collect()
    }

    pub fn players(&self) -> Vec<&Player> {
        self.players.values().collect()
    }

    pub fn track_recorder(&mut self, uid: i32, pid: i32) -> i32 {
        let riid = self.next_riid;
        self.next_riid += 1;
        self.recorders.insert(riid, Recorder { riid, uid, pid, started: false });
        riid
    }

    /// `RECORDER_STATE_STARTED` (0) / `RECORDER_STATE_STOPPED` (1).
    pub fn recorder_event(&mut self, riid: i32, event: i32) -> bool {
        match self.recorders.get_mut(&riid) {
            Some(r) => {
                r.started = event == 0;
                true
            }
            None => false,
        }
    }

    pub fn release_recorder(&mut self, riid: i32) {
        self.recorders.remove(&riid);
    }

    pub fn active_recorders(&self) -> Vec<&Recorder> {
        self.recorders.values().filter(|r| r.started).collect()
    }

    /// An app process died: its players and recorders go away.
    pub fn uid_died(&mut self, uid: i32) {
        self.players.retain(|_, p| p.uid != uid);
        self.recorders.retain(|_, r| r.uid != uid);
    }

    // ------------------------------------------------------------------------------------------------------------------------------
    // persistence: `key=value` lines (the streams that do not follow the host, the ringer mode, the mutes)
    // ------------------------------------------------------------------------------------------------------------------------------

    pub fn save(&self) -> String {
        let mut s = String::new();
        for a in 0..stream::COUNT {
            if ALIAS[a] == a as i32 && !(self.cfg.music_follows_host && a as i32 == stream::MUSIC) {
                s.push_str(&format!("stream.{a}={}\n", self.streams[a].index));
            }
        }
        s.push_str(&format!("ringer={}\nmaster_mute={}\nmic_mute={}\n", self.ringer_mode, self.master_mute as i32, self.mic_mute as i32));
        s
    }

    pub fn load(&mut self, text: &str) {
        let kv: HashMap<&str, i32> = text.lines().filter_map(|l| l.split_once('=')).filter_map(|(k, v)| Some((k.trim(), v.trim().parse().ok()?))).collect();
        for a in 0..stream::COUNT {
            if let Some(v) = kv.get(format!("stream.{a}").as_str()) {
                if ALIAS[a] == a as i32 {
                    self.streams[a].index = (*v).clamp(MIN[a], MAX[a]);
                }
            }
        }
        if let Some(r) = kv.get("ringer") {
            if AudioCore::is_valid_ringer_mode(*r) {
                self.ringer_mode = *r;
            }
        }
        self.master_mute = kv.get("master_mute").copied().unwrap_or(0) != 0;
        self.mic_mute = kv.get("mic_mute").copied().unwrap_or(0) != 0;
    }
}

/// The volume stream a playback usage goes to (`AudioAttributes.USAGE_*` -> `AudioSystem.STREAM_*`, `AudioProductStrategy` of the default config).
pub fn usage_stream(usage: i32) -> i32 {
    match usage {
        2 => stream::VOICE_CALL,        // VOICE_COMMUNICATION
        3 => stream::VOICE_CALL,        // VOICE_COMMUNICATION_SIGNALLING
        4 => stream::ALARM,             // ALARM
        5 => stream::NOTIFICATION,      // NOTIFICATION
        6 => stream::RING,              // NOTIFICATION_TELEPHONY_RINGTONE
        7 | 8 | 9 | 10 => stream::NOTIFICATION, // COMMUNICATION_REQUEST, COMMUNICATION_INSTANT, DELAYED, EVENT
        11 => stream::ACCESSIBILITY,    // ASSISTANCE_ACCESSIBILITY
        13 => stream::SYSTEM,           // ASSISTANCE_SONIFICATION
        _ => stream::MUSIC,             // UNKNOWN, MEDIA, ASSISTANCE_NAVIGATION_GUIDANCE (12), GAME (14), ASSISTANT (16)...
    }
}

#[cfg(test)]
mod tests;
