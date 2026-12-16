//! The functional core of `IModule`: ports, port configs, routes, patches, the stream registry, mute/volume.
//!
//! Plain Rust, no binder, no threads, no clock (CORE_DESIGN.md). It is a port of the *state machine* in
//! `hardware/interfaces/audio/aidl/default/Module.cpp` (android16-qpr2-release): every rule below cites the C++
//! method it comes from. Effects on the outside world (streams that must be told which devices they are
//! connected to, master volume/mute, device connection notifications) are returned as [`ModuleEffect`]s
//! by [`ModuleCore::take_effects`] for the adapter to carry out, the tests assert on them.
//!
//! Deliberately different from the reference module: see `docs/core/rbaudio.md`.

use std::collections::{BTreeMap, BTreeSet};

use crate::types::*;

/// A failed call, mapped by the adapter to a `binder::Status` exception.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HalError {
    /// `EX_ILLEGAL_ARGUMENT`
    IllegalArgument(String),
    /// `EX_ILLEGAL_STATE`
    IllegalState(String),
    /// `EX_UNSUPPORTED_OPERATION`
    Unsupported(String),
}

impl HalError {
    pub fn code(&self) -> i32 {
        match self {
            HalError::IllegalArgument(_) => ex::ILLEGAL_ARGUMENT,
            HalError::IllegalState(_) => ex::ILLEGAL_STATE,
            HalError::Unsupported(_) => ex::UNSUPPORTED_OPERATION,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            HalError::IllegalArgument(m) | HalError::IllegalState(m) | HalError::Unsupported(m) => m,
        }
    }
}

pub type HalResult<T> = Result<T, HalError>;

fn illegal_arg<T>(m: impl Into<String>) -> HalResult<T> {
    Err(HalError::IllegalArgument(m.into()))
}
fn illegal_state<T>(m: impl Into<String>) -> HalResult<T> {
    Err(HalError::IllegalState(m.into()))
}

/// What the adapter has to do after a call (the "Host" of this core).
#[derive(Clone, Debug, PartialEq)]
pub enum ModuleEffect {
    /// `StreamWrapper::setConnectedDevices`: the stream on this mix port config is now connected to these devices
    /// (empty = not connected).
    StreamConnectedDevices { port_config_id: i32, devices: Vec<AudioDevice> },
    /// `onMasterMuteChanged`
    MasterMute(bool),
    /// `onMasterVolumeChanged`
    MasterVolume(f32),
    /// `onExternalDeviceConnectionChanged`
    ExternalDeviceConnectionChanged { port: AudioPort, connected: bool },
    /// `StreamWrapper::setGain` for the streams routed to a port whose gain was configured.
    StreamGain { mix_port_id: i32, gain: f32 },
}

/// `Module::Configuration`: the static description and the current state of the module.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleConfig {
    pub ports: Vec<AudioPort>,
    pub port_configs: Vec<AudioPortConfig>,
    pub initial_configs: Vec<AudioPortConfig>,
    pub patches: Vec<AudioPatch>,
    pub routes: Vec<AudioRoute>,
    pub next_port_id: i32,
    pub next_patch_id: i32,
    /// Profiles a template device port gets when connected (`connectedProfiles`).
    pub connected_profiles: BTreeMap<i32, Vec<AudioProfile>>,
}

impl Default for ModuleConfig {
    fn default() -> Self {
        ModuleConfig {
            ports: vec![],
            port_configs: vec![],
            initial_configs: vec![],
            patches: vec![],
            routes: vec![],
            next_port_id: 1,
            next_patch_id: 1,
            connected_profiles: BTreeMap::new(),
        }
    }
}

// ---- configuration building blocks (Configuration.cpp) ------------------------------------------

fn create_profile(pcm: i8, layouts: &[i32], rates: &[i32]) -> AudioProfile {
    AudioProfile {
        format: AudioFormatDescription::pcm(pcm),
        channel_masks: layouts.iter().map(|l| AudioChannelLayout::LayoutMask(*l)).collect(),
        sample_rates: rates.to_vec(),
        ..Default::default()
    }
}

fn device_ext(device_type: i32, flags: i32, connection: &str) -> AudioPortExt {
    let mut d = AudioPortDeviceExt::default();
    d.device.type_.type_ = device_type;
    if device_type == audio_device_type::IN_MICROPHONE && connection.is_empty() {
        d.device.address = AudioDeviceAddress::Id("bottom".into());
    } else if device_type == audio_device_type::IN_MICROPHONE_BACK && connection.is_empty() {
        d.device.address = AudioDeviceAddress::Id("back".into());
    }
    d.device.type_.connection = connection.to_string();
    d.flags = flags;
    AudioPortExt::Device(d)
}

fn mix_ext(max_open: i32, max_active: i32) -> AudioPortExt {
    AudioPortExt::Mix(AudioPortMixExt { max_open_stream_count: max_open, max_active_stream_count: max_active, ..Default::default() })
}

fn create_port(id: i32, name: &str, flags: i32, is_input: bool, ext: AudioPortExt) -> AudioPort {
    AudioPort {
        id,
        name: name.to_string(),
        flags: if is_input { AudioIoFlags::Input(flags) } else { AudioIoFlags::Output(flags) },
        ext,
        ..Default::default()
    }
}

fn dynamic_port_config(id: i32, port_id: i32, flags: i32, is_input: bool, ext: AudioPortExt) -> AudioPortConfig {
    AudioPortConfig {
        id,
        port_id,
        format: Some(AudioFormatDescription::default()),
        channel_mask: Some(AudioChannelLayout::default()),
        sample_rate: Some(Int { value: 0 }),
        gain: Some(AudioGainConfig::default()),
        flags: Some(if is_input { AudioIoFlags::Input(flags) } else { AudioIoFlags::Output(flags) }),
        ext,
    }
}

fn create_route(sources: &[&AudioPort], sink: &AudioPort) -> AudioRoute {
    AudioRoute { source_port_ids: sources.iter().map(|p| p.id).collect(), sink_port_id: sink.id, is_exclusive: false }
}

/// `internal::getStandard16And24BitPcmAudioProfiles`.
pub fn standard_16_and_24_bit_pcm_profiles() -> Vec<AudioProfile> {
    let mk = |pcm| AudioProfile {
        format: AudioFormatDescription::pcm(pcm),
        channel_masks: vec![AudioChannelLayout::mono(), AudioChannelLayout::stereo()],
        sample_rates: vec![8000, 11025, 16000, 32000, 44100, 48000],
        ..Default::default()
    };
    vec![mk(pcm_type::INT_16_BIT), mk(pcm_type::INT_24_BIT)]
}

impl ModuleConfig {
    /// The configuration of the Rubisco "primary" module. It is `getPrimaryConfiguration()` of the reference HAL
    /// (`Configuration.cpp`) reduced to what a desktop host has, plus the two template ports for a wired headset:
    ///
    /// ```text
    /// device ports : "Speaker" OUT_SPEAKER (default), "Built-In Mic" IN_MICROPHONE (default),
    ///                "Wired Headset" OUT_HEADSET analog, "Wired Headset Mic" IN_HEADSET analog (both connectable templates)
    /// mix ports    : "primary output" PRIMARY (PCM 16-bit and float, mono/stereo, 8k..48k),
    ///                "primary input" (PCM 16-bit, mono/stereo, 8k..48k)
    /// routes       : "primary output" -> "Speaker", "Wired Headset"; "Built-In Mic", "Wired Headset Mic" -> "primary input"
    /// ```
    pub fn primary() -> ModuleConfig {
        let mut c = ModuleConfig::default();
        let rates = [8000, 11025, 16000, 32000, 44100, 48000];
        let layouts = [AudioChannelLayout::LAYOUT_MONO, AudioChannelLayout::LAYOUT_STEREO];

        // Device ports
        let speaker = create_port(
            c.next_port_id,
            "Speaker",
            0,
            false,
            device_ext(audio_device_type::OUT_SPEAKER, 1 << AudioPortDeviceExt::FLAG_INDEX_DEFAULT_DEVICE, ""),
        );
        c.next_port_id += 1;
        c.ports.push(speaker.clone());
        c.initial_configs.push(dynamic_port_config(speaker.id, speaker.id, 0, false, device_ext(audio_device_type::OUT_SPEAKER, 0, "")));

        let mic = create_port(
            c.next_port_id,
            "Built-In Mic",
            0,
            true,
            device_ext(audio_device_type::IN_MICROPHONE, 1 << AudioPortDeviceExt::FLAG_INDEX_DEFAULT_DEVICE, ""),
        );
        c.next_port_id += 1;
        c.ports.push(mic.clone());
        c.initial_configs.push(dynamic_port_config(mic.id, mic.id, 0, true, device_ext(audio_device_type::IN_MICROPHONE, 0, "")));

        let headset_out = create_port(c.next_port_id, "Wired Headset", 0, false, device_ext(audio_device_type::OUT_HEADSET, 0, connection::ANALOG));
        c.next_port_id += 1;
        c.ports.push(headset_out.clone());
        let headset_in = create_port(c.next_port_id, "Wired Headset Mic", 0, true, device_ext(audio_device_type::IN_HEADSET, 0, connection::ANALOG));
        c.next_port_id += 1;
        c.ports.push(headset_in.clone());

        // Mix ports
        let mut out_mix = create_port(c.next_port_id, "primary output", bit_mask(&[output_flags::PRIMARY]), false, mix_ext(0, 0));
        c.next_port_id += 1;
        out_mix.profiles = vec![
            create_profile(pcm_type::INT_16_BIT, &layouts, &rates),
            create_profile(pcm_type::FLOAT_32_BIT, &layouts, &rates),
        ];
        c.ports.push(out_mix.clone());
        let mut in_mix = create_port(c.next_port_id, "primary input", 0, true, mix_ext(0, 1));
        c.next_port_id += 1;
        in_mix.profiles = vec![create_profile(pcm_type::INT_16_BIT, &layouts, &rates)];
        c.ports.push(in_mix.clone());

        c.routes.push(create_route(&[&out_mix], &speaker));
        c.routes.push(create_route(&[&out_mix], &headset_out));
        c.routes.push(create_route(&[&mic, &headset_in], &in_mix));

        // A connected headset: dynamic profiles in the template, the standard ones once connected.
        c.connected_profiles.insert(headset_out.id, standard_16_and_24_bit_pcm_profiles());
        c.connected_profiles.insert(headset_in.id, standard_16_and_24_bit_pcm_profiles());

        c.port_configs = c.initial_configs.clone();
        c
    }
}

// ---- helpers ----------------------------------------------------------------------------------

trait HasId {
    fn id(&self) -> i32;
}
impl HasId for AudioPort {
    fn id(&self) -> i32 {
        self.id
    }
}
impl HasId for AudioPortConfig {
    fn id(&self) -> i32 {
        self.id
    }
}
impl HasId for AudioPatch {
    fn id(&self) -> i32 {
        self.id
    }
}

fn find_by_id<T: HasId>(v: &[T], id: i32) -> Option<usize> {
    v.iter().position(|e| e.id() == id)
}

fn has_dynamic_channel_masks(m: &[AudioChannelLayout]) -> bool {
    m.is_empty() || m.iter().all(|c| *c == AudioChannelLayout::default())
}
fn has_dynamic_format(f: &AudioFormatDescription) -> bool {
    f.is_default()
}
fn has_dynamic_sample_rates(r: &[i32]) -> bool {
    r.is_empty() || r.iter().all(|r| *r == 0)
}
fn is_dynamic_profile(p: &AudioProfile) -> bool {
    has_dynamic_format(&p.format) || has_dynamic_channel_masks(&p.channel_masks) || has_dynamic_sample_rates(&p.sample_rates)
}
fn has_dynamic_profiles_only(profiles: &[AudioProfile]) -> bool {
    profiles.is_empty() || profiles.iter().all(is_dynamic_profile)
}
fn find_audio_profile(port: &AudioPort, format: &AudioFormatDescription) -> Option<AudioProfile> {
    port.profiles.iter().find(|p| p.format == *format).cloned()
}

/// `getPcmSampleSizeInBytes`.
pub fn pcm_sample_size(pcm: i8) -> usize {
    match pcm {
        pcm_type::UINT_8_BIT => 1,
        pcm_type::INT_16_BIT => 2,
        pcm_type::INT_32_BIT | pcm_type::FIXED_Q_8_24 | pcm_type::FLOAT_32_BIT => 4,
        pcm_type::INT_24_BIT => 3,
        _ => 0,
    }
}

/// `getFrameSizeInBytes` (Utils.h).
pub fn frame_size_in_bytes(format: &AudioFormatDescription, layout: &AudioChannelLayout) -> usize {
    if format.is_default() {
        return 0;
    }
    if format.type_ == audio_format_type::PCM {
        pcm_sample_size(format.pcm) * layout.channel_count()
    } else if format.type_ == audio_format_type::NON_PCM {
        // non-PCM: the underlying PCM size ("UINT_8_BIT" by default: frame size 1)
        pcm_sample_size(format.pcm)
    } else {
        0
    }
}

/// `frameCountFromDurationMs`.
pub fn frame_count_from_duration_ms(duration_ms: i32, sample_rate: i32) -> i32 {
    ((duration_ms as i64 * 1000) * sample_rate as i64 / 1_000_000) as i32
}

/// `Module::calculateBufferSizeFramesForPcm`.
pub fn calculate_buffer_size_frames_for_pcm(latency_ms: i32, sample_rate_hz: i32) -> i32 {
    let raw = frame_count_from_duration_ms(latency_ms, sample_rate_hz);
    // Round up to nearest 16 frames since in the framework this is the size of a mixer burst.
    let multiple_of_16 = (raw + 15) & !15;
    if sample_rate_hz < 44100 || multiple_of_16 <= 512 {
        return multiple_of_16;
    }
    // Larger buffers should use powers of 2.
    let mut p = 1;
    while p < multiple_of_16 {
        p <<= 1;
    }
    p
}

/// `kMaximumStreamBufferSizeBytes`.
pub const MAXIMUM_STREAM_BUFFER_SIZE_BYTES: i64 = 1 << 30;
/// `Module::getNominalLatencyMs` default ("arbitrary value", 5 ms in the reference): ours.
pub const NOMINAL_LATENCY_MS: i32 = 10;

/// What a stream needs to know about the port config it is opened on (`StreamContext` minus the queues).
#[derive(Clone, Debug, PartialEq)]
pub struct StreamParams {
    pub port_config_id: i32,
    pub port_id: i32,
    pub mix_port_handle: i32,
    pub format: AudioFormatDescription,
    pub channel_layout: AudioChannelLayout,
    pub sample_rate: i32,
    pub flags: AudioIoFlags,
    pub nominal_latency_ms: i32,
    pub frame_size: usize,
    pub buffer_size_frames: i64,
    pub is_input: bool,
    pub connected_devices: Vec<AudioDevice>,
}

/// The module state machine.
pub struct ModuleCore {
    cfg: ModuleConfig,
    debug: ModuleDebug,
    /// `mPatches`: multimap (port config id or port id) -> patch id.
    patches: Vec<(i32, i32)>,
    /// `mConnectedDevicePorts`: connected device port id -> the mix ports whose profiles it populated.
    connected_device_ports: BTreeMap<i32, BTreeSet<i32>>,
    /// `mStreams`: port config id -> mix port id, for open streams.
    streams: BTreeMap<i32, i32>,
    master_mute: bool,
    master_volume: f32,
    mic_mute: bool,
    effects: Vec<ModuleEffect>,
}

impl ModuleCore {
    pub fn new(config: ModuleConfig) -> ModuleCore {
        let mut m = ModuleCore {
            cfg: config,
            debug: ModuleDebug::default(),
            patches: vec![],
            connected_device_ports: BTreeMap::new(),
            streams: BTreeMap::new(),
            master_mute: false,
            master_volume: 1.0,
            mic_mute: false,
            effects: vec![],
        };
        m.populate_connected_profiles();
        m
    }

    pub fn config(&self) -> &ModuleConfig {
        &self.cfg
    }

    /// The effects produced since the last call.
    pub fn take_effects(&mut self) -> Vec<ModuleEffect> {
        std::mem::take(&mut self.effects)
    }

    /// `Module::populateConnectedProfiles`: connectable device ports with no profiles get the standard ones.
    fn populate_connected_profiles(&mut self) {
        let mut add = vec![];
        for port in &self.cfg.ports {
            if let AudioPortExt::Device(d) = &port.ext {
                if !d.device.type_.connection.is_empty() && port.profiles.is_empty() && !self.cfg.connected_profiles.contains_key(&port.id) {
                    add.push(port.id);
                }
            }
        }
        for id in add {
            self.cfg.connected_profiles.insert(id, standard_16_and_24_bit_pcm_profiles());
        }
    }

    // ---- simple accessors -------------------------------------------------------------------

    pub fn set_module_debug(&mut self, debug: ModuleDebug) -> HalResult<()> {
        if self.debug.simulate_device_connections != debug.simulate_device_connections && !self.connected_device_ports.is_empty() {
            return illegal_state("attempting to change device connections simulation while having external devices connected");
        }
        if debug.stream_transient_state_delay_ms < 0 {
            return illegal_arg("streamTransientStateDelayMs is negative");
        }
        self.debug = debug;
        Ok(())
    }
    pub fn debug(&self) -> ModuleDebug {
        self.debug
    }
    pub fn get_audio_patches(&self) -> Vec<AudioPatch> {
        self.cfg.patches.clone()
    }
    pub fn get_audio_port(&self, id: i32) -> HalResult<AudioPort> {
        match find_by_id(&self.cfg.ports, id) {
            Some(i) => Ok(self.cfg.ports[i].clone()),
            None => illegal_arg(format!("port id {id} not found")),
        }
    }
    pub fn get_audio_port_configs(&self) -> Vec<AudioPortConfig> {
        self.cfg.port_configs.clone()
    }
    pub fn get_audio_ports(&self) -> Vec<AudioPort> {
        self.cfg.ports.clone()
    }
    pub fn get_audio_routes(&self) -> Vec<AudioRoute> {
        self.cfg.routes.clone()
    }
    pub fn get_audio_routes_for_audio_port(&self, id: i32) -> HalResult<Vec<AudioRoute>> {
        if find_by_id(&self.cfg.ports, id).is_none() {
            return illegal_arg(format!("port id {id} not found"));
        }
        Ok(self.routes_for_port(id).into_iter().map(|i| self.cfg.routes[i].clone()).collect())
    }
    fn routes_for_port(&self, port_id: i32) -> Vec<usize> {
        self.cfg
            .routes
            .iter()
            .enumerate()
            .filter(|(_, r)| r.sink_port_id == port_id || r.source_port_ids.contains(&port_id))
            .map(|(i, _)| i)
            .collect()
    }
    fn routable_port_ids(&self, port_id: i32, routes: &[usize]) -> BTreeSet<i32> {
        let mut out = BTreeSet::new();
        for &i in routes {
            let r = &self.cfg.routes[i];
            if r.sink_port_id == port_id {
                out.extend(r.source_port_ids.iter().copied());
            } else {
                out.insert(r.sink_port_id);
            }
        }
        out
    }

    pub fn get_master_mute(&self) -> bool {
        self.master_mute
    }
    pub fn set_master_mute(&mut self, mute: bool) -> HalResult<()> {
        if !self.debug.simulate_device_connections {
            self.effects.push(ModuleEffect::MasterMute(mute));
        }
        self.master_mute = mute;
        Ok(())
    }
    pub fn get_master_volume(&self) -> f32 {
        self.master_volume
    }
    pub fn set_master_volume(&mut self, volume: f32) -> HalResult<()> {
        if (0.0..=1.0).contains(&volume) {
            if !self.debug.simulate_device_connections {
                self.effects.push(ModuleEffect::MasterVolume(volume));
            }
            self.master_volume = volume;
            Ok(())
        } else {
            illegal_arg(format!("invalid master volume value: {volume}"))
        }
    }
    pub fn get_mic_mute(&self) -> bool {
        self.mic_mute
    }
    pub fn set_mic_mute(&mut self, mute: bool) -> HalResult<()> {
        self.mic_mute = mute;
        Ok(())
    }

    /// `Module::getMicrophoneInfos`.
    pub fn get_microphones(&self) -> Vec<MicrophoneInfo> {
        let mut out = vec![];
        for port in &self.cfg.ports {
            if let AudioPortExt::Device(d) = &port.ext {
                let t = d.device.type_.type_;
                if t == audio_device_type::IN_MICROPHONE || t == audio_device_type::IN_MICROPHONE_BACK {
                    let mut mi = MicrophoneInfo::new(&port.name, d.device.clone());
                    mi.group = 0;
                    mi.index_in_the_group = 0;
                    out.push(mi);
                }
            }
        }
        out
    }

    /// `Module::updateAudioMode`: informative only; the mode must be one of the valid ones.
    pub fn update_audio_mode(&mut self, mode: i32) -> HalResult<()> {
        use audio_mode::*;
        if [NORMAL, RINGTONE, IN_CALL, IN_COMMUNICATION, CALL_SCREEN].contains(&mode) {
            Ok(())
        } else {
            illegal_arg(format!("invalid mode {mode}"))
        }
    }

    /// `Module::getMmapPolicyInfos`: no mmap-capable ports -> one `NEVER` entry.
    pub fn get_mmap_policy_infos(&self, _policy_type: i32) -> Vec<AudioMMapPolicyInfo> {
        let mmap_sinks: BTreeSet<i32> =
            self.cfg.ports.iter().filter(|p| p.flags.is_input() && p.flags.has_mmap()).map(|p| p.id).collect();
        let mmap_sources: BTreeSet<i32> =
            self.cfg.ports.iter().filter(|p| !p.flags.is_input() && p.flags.has_mmap()).map(|p| p.id).collect();
        if mmap_sinks.is_empty() && mmap_sources.is_empty() {
            return vec![AudioMMapPolicyInfo { device: AudioDevice::default(), mmap_policy: audio_mmap_policy::NEVER }];
        }
        let mut out = vec![];
        for route in &self.cfg.routes {
            if mmap_sinks.contains(&route.sink_port_id) {
                for src in &route.source_port_ids {
                    if let Some(i) = find_by_id(&self.cfg.ports, *src) {
                        if let AudioPortExt::Device(d) = &self.cfg.ports[i].ext {
                            out.push(AudioMMapPolicyInfo { device: d.device.clone(), mmap_policy: audio_mmap_policy::AUTO });
                        }
                    }
                }
            } else if let Some(i) = find_by_id(&self.cfg.ports, route.sink_port_id) {
                if let AudioPortExt::Device(d) = &self.cfg.ports[i].ext {
                    if route.source_port_ids.iter().any(|s| mmap_sources.contains(s)) {
                        out.push(AudioMMapPolicyInfo { device: d.device.clone(), mmap_policy: audio_mmap_policy::AUTO });
                    }
                }
            }
        }
        out
    }

    // ---- external devices ---------------------------------------------------------------------

    /// `Module::connectExternalDevice`.
    pub fn connect_external_device(&mut self, template: &AudioPort) -> HalResult<AudioPort> {
        let template_id = template.id;
        let t_idx = match find_by_id(&self.cfg.ports, template_id) {
            Some(i) => i,
            None => return illegal_arg(format!("port id {template_id} not found")),
        };
        let mut connected_port;
        {
            let t = &self.cfg.ports[t_idx];
            let Some(t_dev) = t.ext.device() else {
                return illegal_arg(format!("port id {template_id} is not a device port"));
            };
            if t_dev.device.type_.connection.is_empty() {
                return illegal_arg(format!("port id {template_id} is permanently attached"));
            }
            if self.connected_device_ports.contains_key(&template_id) {
                return illegal_arg(format!("port id {template_id} is a connected device port"));
            }
            connected_port = t.clone();
            connected_port.extra_audio_descriptors = template.extra_audio_descriptors.clone();
            let Some(input_dev) = template.ext.device() else {
                return illegal_arg("the port to connect has no device extension");
            };
            let AudioPortExt::Device(cd) = &mut connected_port.ext else { unreachable!() };
            cd.device.address = input_dev.device.address.clone();
            // Check if there is already a connected port for the same external device.
            for (cp_id, _) in &self.connected_device_ports {
                let ci = find_by_id(&self.cfg.ports, *cp_id).expect("connected port exists");
                if self.cfg.ports[ci].ext.device().map(|d| &d.device) == Some(&cd.device) {
                    return illegal_state(format!("device {:?} is already connected at the device port id {cp_id}", cd.device));
                }
            }
        }
        let routes_to_mix = self.routes_for_port(template_id);
        let routable_mix_ids = self.routable_port_ids(template_id, &routes_to_mix);
        let next_port_id = self.cfg.next_port_id;
        self.cfg.next_port_id += 1;
        // `simulateDeviceConnections` / a module that does not need to query the device: use the stored profiles.
        if has_dynamic_profiles_only(&connected_port.profiles) {
            if let Some(p) = self.cfg.connected_profiles.get(&template_id) {
                connected_port.profiles = p.clone();
            }
        }
        if has_dynamic_profiles_only(&connected_port.profiles) {
            // Possible case 2: all routable mix ports must have static profiles.
            if let Some(m) = self.cfg.ports.iter().find(|p| routable_mix_ids.contains(&p.id) && has_dynamic_profiles_only(&p.profiles)) {
                return illegal_state(format!(
                    "connected port only has dynamic profiles after connecting external device, and there exist a routable mix port with dynamic profiles: {}",
                    m.name
                ));
            }
        }
        connected_port.id = next_port_id;
        let mut populated = BTreeSet::new();
        self.cfg.ports.push(connected_port.clone());
        self.effects.push(ModuleEffect::ExternalDeviceConnectionChanged { port: connected_port.clone(), connected: true });

        // Routes: where the template is a source, add the connected port to the sources; otherwise create a copy.
        let mut new_routes = vec![];
        for &ri in &routes_to_mix {
            let r = &mut self.cfg.routes[ri];
            if r.sink_port_id == template_id {
                new_routes.push(AudioRoute { source_port_ids: r.source_port_ids.clone(), sink_port_id: connected_port.id, is_exclusive: r.is_exclusive });
            } else {
                r.source_port_ids.push(connected_port.id);
            }
        }
        self.cfg.routes.extend(new_routes);

        if !has_dynamic_profiles_only(&connected_port.profiles) && !routable_mix_ids.is_empty() {
            // A mix port with dynamic profiles takes the profiles of the connected device.
            let already: Vec<BTreeSet<i32>> = self.connected_device_ports.values().cloned().collect();
            for port in self.cfg.ports.iter_mut() {
                if !routable_mix_ids.contains(&port.id) {
                    continue;
                }
                if has_dynamic_profiles_only(&port.profiles) {
                    port.profiles = connected_port.profiles.clone();
                    populated.insert(port.id);
                } else if already.iter().any(|s| s.contains(&port.id)) {
                    // profiles were populated by a previous connection
                    populated.insert(port.id);
                }
            }
        }
        self.connected_device_ports.insert(connected_port.id, populated);
        Ok(connected_port)
    }

    /// `Module::disconnectExternalDevice`.
    pub fn disconnect_external_device(&mut self, port_id: i32) -> HalResult<()> {
        let Some(pi) = find_by_id(&self.cfg.ports, port_id) else {
            return illegal_arg(format!("port id {port_id} not found"));
        };
        if self.cfg.ports[pi].ext.device().is_none() {
            return illegal_arg(format!("port id {port_id} is not a device port"));
        }
        if !self.connected_device_ports.contains_key(&port_id) {
            return illegal_arg(format!("port id {port_id} is not a connected device port"));
        }
        // A configuration provided by the client prevents the disconnection.
        let has_client_config = self.cfg.port_configs.iter().any(|c| {
            c.port_id == port_id
                && match find_by_id(&self.cfg.initial_configs, c.id) {
                    None => true,
                    Some(i) => *c != self.cfg.initial_configs[i],
                }
        });
        if has_client_config {
            return illegal_state(format!("port id {port_id} has a non-default config"));
        }
        let port = self.cfg.ports.remove(pi);
        self.effects.push(ModuleEffect::ExternalDeviceConnectionChanged { port, connected: false });
        // Remove the routes of the port.
        let mut routes = std::mem::take(&mut self.cfg.routes);
        routes.retain(|r| r.sink_port_id != port_id);
        for r in routes.iter_mut() {
            r.source_port_ids.retain(|s| *s != port_id);
        }
        self.cfg.routes = routes;
        // Clear profiles of the mix ports not connected to any other device port.
        let mut to_clear = self.connected_device_ports.remove(&port_id).unwrap_or_default();
        for others in self.connected_device_ports.values() {
            for m in others {
                to_clear.remove(m);
            }
        }
        for m in to_clear {
            if let Some(i) = find_by_id(&self.cfg.ports, m) {
                self.cfg.ports[i].profiles.clear();
            }
        }
        Ok(())
    }

    /// `Module::prepareToDisconnectExternalDevice`: validates only (the reference does nothing else).
    pub fn prepare_to_disconnect_external_device(&mut self, port_id: i32) -> HalResult<()> {
        let Some(pi) = find_by_id(&self.cfg.ports, port_id) else {
            return illegal_arg(format!("port id {port_id} not found"));
        };
        if self.cfg.ports[pi].ext.device().is_none() {
            return illegal_arg(format!("port id {port_id} is not a device port"));
        }
        if !self.connected_device_ports.contains_key(&port_id) {
            return illegal_arg(format!("port id {port_id} is not a connected device port"));
        }
        Ok(())
    }

    // ---- port configs ---------------------------------------------------------------------

    /// `Module::generateDefaultPortConfig`.
    fn generate_default_port_config(&self, port: &AudioPort) -> Option<AudioPortConfig> {
        let allow_dynamic = port.ext.device().is_some();
        for profile in &port.profiles {
            if is_dynamic_profile(profile) {
                continue;
            }
            return Some(AudioPortConfig {
                port_id: port.id,
                format: Some(profile.format.clone()),
                channel_mask: Some(profile.channel_masks[0]),
                sample_rate: Some(Int { value: profile.sample_rates[0] }),
                flags: Some(port.flags),
                ext: port.ext.clone(),
                ..Default::default()
            });
        }
        if allow_dynamic {
            return Some(AudioPortConfig {
                port_id: port.id,
                format: Some(AudioFormatDescription::default()),
                channel_mask: Some(AudioChannelLayout::default()),
                sample_rate: Some(Int { value: 0 }),
                flags: Some(port.flags),
                ext: port.ext.clone(),
                ..Default::default()
            });
        }
        None
    }

    /// `Module::setAudioPortConfig` / `setAudioPortConfigImpl`: returns (applied, suggested).
    pub fn set_audio_port_config(&mut self, requested: &AudioPortConfig) -> HalResult<(bool, AudioPortConfig)> {
        let existing = if requested.id != 0 {
            match find_by_id(&self.cfg.port_configs, requested.id) {
                Some(i) => Some(i),
                None => return illegal_arg(format!("existing port config id {} not found", requested.id)),
            }
        } else {
            None
        };
        let port_id = match existing {
            Some(i) => self.cfg.port_configs[i].port_id,
            None => requested.port_id,
        };
        if port_id == 0 {
            return illegal_arg("requested port config does not specify portId");
        }
        let Some(pi) = find_by_id(&self.cfg.ports, port_id) else {
            return illegal_arg(format!("requested port config points to non-existent portId {port_id}"));
        };
        let port = self.cfg.ports[pi].clone();
        if let AudioPortExt::Device(d) = &port.ext {
            if !d.device.type_.connection.is_empty() && !self.connected_device_ports.contains_key(&port_id) {
                return illegal_arg(format!("requested portId {port_id} is not connected to an external device (is it a template port?)"));
            }
        }
        let mut suggested = match existing {
            Some(i) => self.cfg.port_configs[i].clone(),
            None => match self.generate_default_port_config(&port) {
                Some(c) => c,
                None => return illegal_arg(format!("unable generate a default config for port {port_id}")),
            },
        };
        // Device ports with only dynamic profiles are used for devices connected via a DSP, which takes care of
        // their actual configuration automatically.
        let allow_dynamic = port.ext.device().is_some() && has_dynamic_profiles_only(&port.profiles);
        let mut requested_is_valid = true;
        let mut requested_is_fully_specified = true;

        match &requested.flags {
            Some(f) => {
                if *f != port.flags {
                    requested_is_valid = false;
                }
            }
            None => requested_is_fully_specified = false,
        }

        let mut port_profile = AudioProfile::default();
        match &requested.format {
            Some(f) => {
                if (f.is_default() && allow_dynamic) || find_audio_profile(&port, f).is_some() {
                    suggested.format = Some(f.clone());
                } else {
                    requested_is_valid = false;
                }
            }
            None => requested_is_fully_specified = false,
        }
        {
            let cur = suggested.format.clone().unwrap_or_default();
            if !(cur.is_default() && allow_dynamic) {
                match find_audio_profile(&port, &cur) {
                    Some(p) => port_profile = p,
                    None => return illegal_arg(format!("port {port_id} does not support format {cur:?} anymore")),
                }
            }
        }
        match &requested.channel_mask {
            Some(m) => {
                if (*m == AudioChannelLayout::default() && allow_dynamic) || port_profile.channel_masks.contains(m) {
                    suggested.channel_mask = Some(*m);
                } else {
                    requested_is_valid = false;
                }
            }
            None => requested_is_fully_specified = false,
        }
        match &requested.sample_rate {
            Some(r) => {
                if (r.value == 0 && allow_dynamic) || port_profile.sample_rates.contains(&r.value) {
                    suggested.sample_rate = Some(*r);
                } else {
                    requested_is_valid = false;
                }
            }
            None => requested_is_fully_specified = false,
        }
        if let Some(g) = &requested.gain {
            // Deliberately different from `Module::setAudioPortConfigImpl`: a port that has no gain controls accepts and
            // ignores a gain config instead of failing with EX_ILLEGAL_ARGUMENT ("gains for port is undefined"). The real
            // audioserver (Hal2AidlMapper::findOrCreateDevicePortConfig) copies the *initial* device port config, whose `gain`
            // is a default `AudioGainConfig` (as `Configuration.cpp` makes it), back into every request.
            if !port.gains.is_empty() {
                self.set_audio_port_config_gain(&port, g)?;
            }
            suggested.gain = Some(g.clone());
        }
        if !matches!(requested.ext, AudioPortExt::Unspecified(_)) {
            if requested.ext.tag() == suggested.ext.tag() {
                if let (AudioPortExt::Mix(src), AudioPortExt::Mix(dst)) = (&requested.ext, &mut suggested.ext) {
                    // 'AudioMixPortExt.handle' and '.usecase' are set by the client
                    dst.handle = src.handle;
                    dst.usecase = src.usecase;
                }
            } else {
                requested_is_valid = false;
            }
        }

        if existing.is_none() && requested_is_valid && requested_is_fully_specified {
            suggested.id = self.cfg.next_port_id;
            self.cfg.next_port_id += 1;
            self.cfg.port_configs.push(suggested.clone());
            Ok((true, suggested))
        } else if let (Some(i), true) = (existing, requested_is_valid) {
            self.cfg.port_configs[i] = suggested.clone();
            Ok((true, suggested))
        } else {
            Ok((false, suggested))
        }
    }

    /// `Module::setAudioPortConfigGain`.
    fn set_audio_port_config_gain(&mut self, port: &AudioPort, g: &AudioGainConfig) -> HalResult<()> {
        if g.index < 0 || g.index as usize >= port.gains.len() {
            return illegal_arg(format!("gains for port {} is undefined", port.id));
        }
        let pg = &port.gains[g.index as usize];
        if pg.step_value == 0 {
            return illegal_arg("port gain step value is 0");
        }
        let (min, max) = (pg.min_value, pg.max_value);
        let value = g.values.first().copied().unwrap_or(0);
        if value > max || value < min {
            return illegal_arg(format!("gain value {value} out of range of min and max gain config"));
        }
        let gain_index = (value - min) / pg.step_value;
        let total_steps = (max - min) / pg.step_value;
        if total_steps == 0 {
            return illegal_arg("difference between port gain min value and max value is less than step value");
        }
        // Root-power quantities: 10^((minMb + (maxMb - minMb) * gainIndex / totalSteps) / 2000)
        let gain = 10f32.powf((min as f32 + (max - min) as f32 * (gain_index as f32 / total_steps as f32)) / 2000.0);
        for route in &self.cfg.routes {
            if route.sink_port_id != port.id {
                continue;
            }
            for src in &route.source_port_ids {
                self.effects.push(ModuleEffect::StreamGain { mix_port_id: *src, gain });
            }
        }
        Ok(())
    }

    /// `Module::resetAudioPortConfig`.
    pub fn reset_audio_port_config(&mut self, id: i32) -> HalResult<()> {
        let Some(i) = find_by_id(&self.cfg.port_configs, id) else {
            return illegal_arg(format!("port config id {id} not found"));
        };
        if self.streams.contains_key(&id) {
            return illegal_state(format!("port config id {id} has a stream opened on it"));
        }
        if let Some((_, patch)) = self.patches.iter().find(|(k, _)| *k == id) {
            return illegal_state(format!("port config id {id} is used by the patch with id {patch}"));
        }
        match find_by_id(&self.cfg.initial_configs, id) {
            None => {
                self.cfg.port_configs.remove(i);
            }
            Some(ii) => {
                if self.cfg.port_configs[i] != self.cfg.initial_configs[ii] {
                    self.cfg.port_configs[i] = self.cfg.initial_configs[ii].clone();
                }
            }
        }
        Ok(())
    }

    // ---- patches ----------------------------------------------------------------------------

    fn cleanup_patch(&mut self, patch_id: i32) {
        self.patches.retain(|(_, p)| *p != patch_id);
    }

    fn register_patch(&mut self, patch: &AudioPatch) {
        let mut add = vec![];
        for id in patch.source_port_config_ids.iter().chain(patch.sink_port_config_ids.iter()) {
            if let Some(ci) = find_by_id(&self.cfg.port_configs, *id) {
                add.push((*id, patch.id));
                let port_id = self.cfg.port_configs[ci].port_id;
                if port_id != *id {
                    add.push((port_id, patch.id));
                }
            }
        }
        self.patches.extend(add);
    }

    fn devices_from_device_port_config_ids(&self, ids: &BTreeSet<i32>) -> Vec<AudioDevice> {
        let mut out = vec![];
        for id in ids {
            let Some(i) = find_by_id(&self.cfg.port_configs, *id) else { continue };
            if let AudioPortExt::Device(d) = &self.cfg.port_configs[i].ext {
                out.push(d.device.clone());
            }
        }
        out
    }

    /// `Module::findConnectedPortConfigIds`.
    fn find_connected_port_config_ids(&self, port_config_id: i32) -> BTreeSet<i32> {
        let mut out = BTreeSet::new();
        for (k, patch_id) in &self.patches {
            if *k != port_config_id {
                continue;
            }
            let Some(pi) = find_by_id(&self.cfg.patches, *patch_id) else { continue };
            let patch = &self.cfg.patches[pi];
            if patch.source_port_config_ids.contains(&port_config_id) {
                out.extend(patch.sink_port_config_ids.iter().copied());
            } else {
                out.extend(patch.source_port_config_ids.iter().copied());
            }
        }
        out
    }

    /// `Module::findConnectedDevices`.
    pub fn find_connected_devices(&self, port_config_id: i32) -> Vec<AudioDevice> {
        self.devices_from_device_port_config_ids(&self.find_connected_port_config_ids(port_config_id))
    }

    /// `Module::updateStreamsConnectedState`: tells the streams about the devices they are connected to.
    fn update_streams_connected_state(&mut self, old_patch: &AudioPatch, new_patch: &AudioPatch) {
        type Connections = BTreeMap<i32, BTreeSet<i32>>;
        let fill = |streams: &BTreeMap<i32, i32>, patch: &AudioPatch| -> Connections {
            let mut c = Connections::new();
            if patch.source_port_config_ids.iter().any(|id| streams.contains_key(id)) {
                // sources are mix ports
                for mix in &patch.source_port_config_ids {
                    c.entry(*mix).or_default().extend(patch.sink_port_config_ids.iter().copied());
                }
            } else if patch.sink_port_config_ids.iter().any(|id| streams.contains_key(id)) {
                for mix in &patch.sink_port_config_ids {
                    c.entry(*mix).or_default().extend(patch.source_port_config_ids.iter().copied());
                }
            }
            c
        };
        let old = fill(&self.streams, old_patch);
        let new = fill(&self.streams, new_patch);
        // disconnection step: mix ports only in the old patch
        for (mix, _) in &old {
            if !new.contains_key(mix) {
                self.effects.push(ModuleEffect::StreamConnectedDevices { port_config_id: *mix, devices: vec![] });
            }
        }
        // connection step: new or changed
        for (mix, devs) in &new {
            if old.get(mix) != Some(devs) {
                let devices = self.devices_from_device_port_config_ids(devs);
                self.effects.push(ModuleEffect::StreamConnectedDevices { port_config_id: *mix, devices });
            }
        }
    }

    /// `Module::setAudioPatch`.
    pub fn set_audio_patch(&mut self, requested: &AudioPatch) -> HalResult<AudioPatch> {
        if requested.source_port_config_ids.is_empty() {
            return illegal_arg("requested patch has empty sources list");
        }
        if !all_unique(&requested.source_port_config_ids) {
            return illegal_arg("requested patch has duplicate ids in the sources list");
        }
        if requested.sink_port_config_ids.is_empty() {
            return illegal_arg("requested patch has empty sinks list");
        }
        if !all_unique(&requested.sink_port_config_ids) {
            return illegal_arg("requested patch has duplicate ids in the sinks list");
        }
        let mut sources = vec![];
        for id in &requested.source_port_config_ids {
            match find_by_id(&self.cfg.port_configs, *id) {
                Some(i) => sources.push(self.cfg.port_configs[i].clone()),
                None => return illegal_arg(format!("source port config id {id} not found")),
            }
        }
        let mut sinks = vec![];
        for id in &requested.sink_port_config_ids {
            match find_by_id(&self.cfg.port_configs, *id) {
                Some(i) => sinks.push(self.cfg.port_configs[i].clone()),
                None => return illegal_arg(format!("sink port config id {id} not found")),
            }
        }
        // bool: whether a non-exclusive route is available. If only an exclusive route is available, the patch can
        // not be established if there is any other patch which currently uses the sink port.
        let mut allowed_sink_ports: BTreeMap<i32, bool> = BTreeMap::new();
        for src in &sources {
            for r in &self.cfg.routes {
                if r.source_port_ids.contains(&src.port_id) {
                    let e = allowed_sink_ports.entry(r.sink_port_id).or_insert(false);
                    if !*e {
                        // prefer non-exclusive
                        *e = !r.is_exclusive;
                    }
                }
            }
        }
        for sink in &sinks {
            if !allowed_sink_ports.contains_key(&sink.port_id) {
                return illegal_arg(format!("there is no route to the sink port id {}", sink.port_id));
            }
        }
        let existing = if requested.id != 0 {
            match find_by_id(&self.cfg.patches, requested.id) {
                Some(i) => Some(i),
                None => return illegal_arg(format!("not found existing patch id {}", requested.id)),
            }
        } else {
            None
        };
        let patches_backup = self.patches.clone();
        if let Some(i) = existing {
            let id = self.cfg.patches[i].id;
            self.cleanup_patch(id);
        }
        for (sink_port_id, non_exclusive) in &allowed_sink_ports {
            if !*non_exclusive && self.patches.iter().any(|(k, _)| k == sink_port_id) {
                self.patches = patches_backup;
                return illegal_state(format!("sink port id {sink_port_id} is exclusive and is already used by some other patch"));
            }
        }
        // The highest sample rate among the mix port configs gives the buffer size and the latency.
        let mix_cfgs = if matches!(sources[0].ext, AudioPortExt::Mix(_)) { &sources } else { &sinks };
        let mut rates: BTreeMap<i32, &AudioPortConfig> = BTreeMap::new();
        for m in mix_cfgs {
            rates.entry(m.sample_rate.map(|r| r.value).unwrap_or(0)).or_insert(m);
        }
        let (max_rate, max_cfg) = rates.iter().next_back().map(|(r, c)| (*r, *c)).expect("at least one mix");
        let latency_ms = NOMINAL_LATENCY_MS;
        let format = max_cfg.format.clone().unwrap_or_default();
        let min_frames = match self.calculate_buffer_size_frames(&format, latency_ms, max_rate) {
            Ok(f) => f,
            Err(e) => {
                self.patches = patches_backup;
                return Err(e);
            }
        };
        let mut result = requested.clone();
        result.minimum_stream_buffer_size_frames = min_frames;
        result.latencies_ms = vec![latency_ms; result.sink_port_config_ids.len()];
        let old_patch;
        match existing {
            None => {
                result.id = self.cfg.next_patch_id;
                self.cfg.next_patch_id += 1;
                self.cfg.patches.push(result.clone());
                old_patch = AudioPatch::default();
            }
            Some(i) => {
                old_patch = self.cfg.patches[i].clone();
                self.cfg.patches[i] = result.clone();
            }
        }
        self.register_patch(&result);
        self.update_streams_connected_state(&old_patch, &result);
        Ok(result)
    }

    /// `Module::resetAudioPatch`.
    pub fn reset_audio_patch(&mut self, patch_id: i32) -> HalResult<()> {
        let Some(i) = find_by_id(&self.cfg.patches, patch_id) else {
            return illegal_arg(format!("patch id {patch_id} not found"));
        };
        let patch = self.cfg.patches[i].clone();
        self.cleanup_patch(patch_id);
        self.update_streams_connected_state(&patch, &AudioPatch::default());
        self.cfg.patches.remove(i);
        Ok(())
    }

    /// `Module::calculateBufferSizeFrames`.
    pub fn calculate_buffer_size_frames(&self, format: &AudioFormatDescription, latency_ms: i32, rate: i32) -> HalResult<i32> {
        if format.type_ == audio_format_type::PCM {
            Ok(calculate_buffer_size_frames_for_pcm(latency_ms, rate))
        } else {
            Err(HalError::Unsupported(format!("format {format:?} is not supported")))
        }
    }

    // ---- streams ---------------------------------------------------------------------------

    /// `Module::findPortIdForNewStream`.
    fn find_port_for_new_stream(&self, port_config_id: i32) -> HalResult<AudioPort> {
        let Some(ci) = find_by_id(&self.cfg.port_configs, port_config_id) else {
            return illegal_arg(format!("existing port config id {port_config_id} not found"));
        };
        let port_id = self.cfg.port_configs[ci].port_id;
        let Some(pi) = find_by_id(&self.cfg.ports, port_id) else {
            return illegal_arg(format!("port id {port_id} used by port config id {port_config_id} not found"));
        };
        if self.streams.contains_key(&port_config_id) {
            return illegal_state(format!("port config id {port_config_id} already has a stream opened on it"));
        }
        let port = &self.cfg.ports[pi];
        let Some(mix) = port.ext.mix() else {
            return illegal_arg(format!("port config id {port_config_id} does not correspond to a mix port"));
        };
        let max = mix.max_open_stream_count;
        if max != 0 && self.streams.values().filter(|p| **p == port_id).count() >= max as usize {
            return illegal_state(format!("port id {port_id} has already reached maximum allowed opened stream count: {max}"));
        }
        Ok(port.clone())
    }

    /// The common part of `openInputStream`/`openOutputStream` and `createStreamContext`: validates the request
    /// and computes the stream parameters. The stream is not registered yet ([`ModuleCore::register_stream`]).
    ///
    /// `has_offload_info`/`has_callback` carry the presence of the arguments of the same name.
    pub fn prepare_stream(
        &self,
        port_config_id: i32,
        buffer_size_frames: i64,
        want_input: bool,
        has_offload_info: bool,
        has_callback: bool,
    ) -> HalResult<StreamParams> {
        let port = self.find_port_for_new_stream(port_config_id)?;
        if port.flags.is_input() != want_input {
            return illegal_arg(format!(
                "port config id {port_config_id} does not correspond to {} mix port",
                if want_input { "an input" } else { "an output" }
            ));
        }
        if !want_input {
            if port.flags.has(output_flags::COMPRESS_OFFLOAD) && !has_offload_info {
                return illegal_arg(format!("port id {} has COMPRESS_OFFLOAD flag set, requires offload info", port.id));
            }
            if port.flags.has(output_flags::NON_BLOCKING) && !has_callback {
                return illegal_arg(format!("port id {} has NON_BLOCKING flag set, requires async callback", port.id));
            }
        }
        // createStreamContext
        if buffer_size_frames <= 0 {
            return illegal_arg(format!("non-positive buffer size {buffer_size_frames}"));
        }
        let ci = find_by_id(&self.cfg.port_configs, port_config_id).expect("checked");
        let pc = &self.cfg.port_configs[ci];
        let format = pc.format.clone().unwrap_or_default();
        let layout = pc.channel_mask.unwrap_or_default();
        let rate = pc.sample_rate.map(|r| r.value).unwrap_or(0);
        let flags = pc.flags.unwrap_or(port.flags);
        let nominal = NOMINAL_LATENCY_MS;
        let min_frames = self.calculate_buffer_size_frames(&format, nominal, rate).map_err(|_| HalError::IllegalState("unsupported format".into()))?;
        if buffer_size_frames < min_frames as i64 {
            return illegal_arg(format!("insufficient buffer size {buffer_size_frames}, must be at least {min_frames}"));
        }
        let frame_size = frame_size_in_bytes(&format, &layout);
        if frame_size == 0 {
            return illegal_arg(format!("could not calculate frame size for port config {pc:?}"));
        }
        if frame_size as i64 > MAXIMUM_STREAM_BUFFER_SIZE_BYTES / buffer_size_frames {
            return illegal_arg(format!(
                "buffer size {buffer_size_frames} frames is too large, maximum size is {}",
                MAXIMUM_STREAM_BUFFER_SIZE_BYTES / frame_size as i64
            ));
        }
        if flags.has_mmap() {
            return Err(HalError::Unsupported("MMap streams are not supported".into()));
        }
        let handle = pc.ext.mix().map(|m| m.handle).unwrap_or(0);
        let connected_devices = if self.patches.iter().any(|(k, _)| *k == port_config_id) { self.find_connected_devices(port_config_id) } else { vec![] };
        Ok(StreamParams {
            port_config_id,
            port_id: port.id,
            mix_port_handle: handle,
            format,
            channel_layout: layout,
            sample_rate: rate,
            flags,
            nominal_latency_ms: nominal,
            frame_size,
            buffer_size_frames,
            is_input: want_input,
            connected_devices,
        })
    }

    /// The stream opened on `port_config_id` is registered (after [`prepare_stream`](Self::prepare_stream)).
    pub fn register_stream(&mut self, port_config_id: i32, port_id: i32) {
        self.streams.insert(port_config_id, port_id);
    }

    /// The stream was closed (`StreamWrapper` destroyed).
    pub fn unregister_stream(&mut self, port_config_id: i32) {
        self.streams.remove(&port_config_id);
    }

    pub fn open_stream_count(&self) -> usize {
        self.streams.len()
    }
}

fn all_unique(v: &[i32]) -> bool {
    let s: BTreeSet<i32> = v.iter().copied().collect();
    s.len() == v.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> ModuleCore {
        ModuleCore::new(ModuleConfig::primary())
    }

    fn port_named(m: &ModuleCore, name: &str) -> AudioPort {
        m.get_audio_ports().into_iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no port {name}"))
    }

    fn mix_request(port: &AudioPort, handle: i32, rate: i32, pcm: i8, layout: AudioChannelLayout) -> AudioPortConfig {
        AudioPortConfig {
            port_id: port.id,
            sample_rate: Some(Int { value: rate }),
            channel_mask: Some(layout),
            format: Some(AudioFormatDescription::pcm(pcm)),
            flags: Some(port.flags),
            ext: AudioPortExt::Mix(AudioPortMixExt { handle, usecase: AudioPortMixExtUseCase::Stream(3), ..Default::default() }),
            ..Default::default()
        }
    }

    fn out_config(m: &mut ModuleCore) -> (AudioPort, AudioPortConfig) {
        let out = port_named(m, "primary output");
        let (applied, cfg) = m.set_audio_port_config(&mix_request(&out, 13, 48000, pcm_type::INT_16_BIT, AudioChannelLayout::stereo())).unwrap();
        assert!(applied);
        (out, cfg)
    }

    #[test]
    fn primary_configuration_shape() {
        let m = core();
        let ports = m.get_audio_ports();
        let names: Vec<&str> = ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Speaker", "Built-In Mic", "Wired Headset", "Wired Headset Mic", "primary output", "primary input"]);
        assert_eq!(ports.iter().map(|p| p.id).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6]);
        // the device ports have initial (dynamic) configs, ids = port ids
        let cfgs = m.get_audio_port_configs();
        assert_eq!(cfgs.iter().map(|c| (c.id, c.port_id)).collect::<Vec<_>>(), vec![(1, 1), (2, 2)]);
        assert_eq!(cfgs[0].sample_rate, Some(Int { value: 0 }));
        assert_eq!(cfgs[0].format, Some(AudioFormatDescription::default()));
        // the speaker is the default device, the output mix port is PRIMARY
        assert_eq!(ports[0].ext.device().unwrap().flags & 1, 1);
        assert!(ports[4].flags.has(output_flags::PRIMARY));
        // routes
        let routes = m.get_audio_routes();
        assert_eq!(routes.len(), 3);
        assert_eq!(routes[0], AudioRoute { source_port_ids: vec![5], sink_port_id: 1, is_exclusive: false });
        assert_eq!(routes[2], AudioRoute { source_port_ids: vec![2, 4], sink_port_id: 6, is_exclusive: false });
        // route queries
        assert_eq!(m.get_audio_routes_for_audio_port(5).unwrap().len(), 2);
        assert_eq!(m.get_audio_routes_for_audio_port(2).unwrap().len(), 1);
        assert_eq!(m.get_audio_routes_for_audio_port(77).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(m.get_audio_port(6).unwrap().name, "primary input");
        assert!(m.get_audio_port(0).is_err());
        // microphones: the built-in one only (the headset mic is not IN_MICROPHONE)
        let mics = m.get_microphones();
        assert_eq!(mics.len(), 1);
        assert_eq!(mics[0].id, "Built-In Mic");
        assert_eq!((mics[0].group, mics[0].index_in_the_group), (0, 0));
        assert_eq!(mics[0].device.address, AudioDeviceAddress::Id("bottom".into()));
    }

    #[test]
    fn set_audio_port_config_creates_updates_and_suggests() {
        let mut m = core();
        let out = port_named(&m, "primary output");
        // fully specified and valid: created with a fresh id
        let (applied, cfg) = m.set_audio_port_config(&mix_request(&out, 7, 44100, pcm_type::INT_16_BIT, AudioChannelLayout::mono())).unwrap();
        assert!(applied);
        assert_eq!(cfg.id, 7); // ids 1..6 are ports (and the 2 initial configs share their port ids), 7 is the next free id
        assert_eq!(cfg.port_id, out.id);
        assert_eq!(cfg.ext.mix().unwrap().handle, 7);
        assert_eq!(m.get_audio_port_configs().len(), 3);
        // unsupported sample rate: not applied, suggestion has the default of the port
        let mut bad = mix_request(&out, 7, 12345, pcm_type::INT_16_BIT, AudioChannelLayout::mono());
        let (applied, sugg) = m.set_audio_port_config(&bad).unwrap();
        assert!(!applied);
        assert_eq!(sugg.sample_rate, Some(Int { value: 8000 }), "the first profile's first rate");
        assert_eq!(m.get_audio_port_configs().len(), 3);
        // not fully specified: not applied either
        bad = AudioPortConfig { port_id: out.id, sample_rate: Some(Int { value: 48000 }), ..Default::default() };
        let (applied, _) = m.set_audio_port_config(&bad).unwrap();
        assert!(!applied);
        // update an existing config
        let upd = AudioPortConfig { id: cfg.id, sample_rate: Some(Int { value: 32000 }), ..Default::default() };
        let (applied, c2) = m.set_audio_port_config(&upd).unwrap();
        assert!(applied);
        assert_eq!(c2.sample_rate, Some(Int { value: 32000 }));
        assert_eq!(m.get_audio_port_configs().iter().find(|c| c.id == cfg.id).unwrap().sample_rate, Some(Int { value: 32000 }));
        // wrong flags: invalid
        let mut wf = mix_request(&out, 7, 48000, pcm_type::INT_16_BIT, AudioChannelLayout::stereo());
        wf.flags = Some(AudioIoFlags::Output(0));
        assert!(!m.set_audio_port_config(&wf).unwrap().0);
        // errors
        assert_eq!(m.set_audio_port_config(&AudioPortConfig { id: 999, ..Default::default() }).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert!(m.set_audio_port_config(&AudioPortConfig::default()).is_err(), "no portId");
        assert!(m.set_audio_port_config(&AudioPortConfig { port_id: 999, ..Default::default() }).is_err());
        // a format that is not in the profiles: not valid; float is
        let (applied, _) = m.set_audio_port_config(&mix_request(&out, 7, 48000, pcm_type::INT_24_BIT, AudioChannelLayout::stereo())).unwrap();
        assert!(!applied);
        let (applied, _) = m.set_audio_port_config(&mix_request(&out, 8, 48000, pcm_type::FLOAT_32_BIT, AudioChannelLayout::stereo())).unwrap();
        assert!(applied);
        // a mix ext of the wrong kind
        let mut wk = mix_request(&out, 7, 48000, pcm_type::INT_16_BIT, AudioChannelLayout::stereo());
        wk.ext = AudioPortExt::Session(1);
        assert!(!m.set_audio_port_config(&wk).unwrap().0);
    }

    #[test]
    fn reset_port_config_rules() {
        let mut m = core();
        let (_, cfg) = out_config(&mut m);
        // a client config is erased; an initial one is only reset
        m.reset_audio_port_config(cfg.id).unwrap();
        assert!(m.get_audio_port_configs().iter().all(|c| c.id != cfg.id));
        assert_eq!(m.reset_audio_port_config(cfg.id).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // an initial (device) config stays, reset to its initial value
        m.reset_audio_port_config(1).unwrap();
        assert!(m.get_audio_port_configs().iter().any(|c| c.id == 1), "initial config stays");
        assert_eq!(m.get_audio_port_configs().iter().find(|c| c.id == 1).unwrap().sample_rate, Some(Int { value: 0 }));
    }

    #[test]
    fn patches_connect_streams_and_report_devices() {
        let mut m = core();
        let (out, mix_cfg) = out_config(&mut m);
        let speaker_cfg = 1;
        // open a stream first, then patch (the "not recommended" order, but allowed)
        let params = m.prepare_stream(mix_cfg.id, 1024, false, false, false).unwrap();
        assert!(params.connected_devices.is_empty());
        assert_eq!(params.frame_size, 4);
        assert_eq!(params.buffer_size_frames, 1024);
        assert_eq!(params.mix_port_handle, 13);
        m.register_stream(mix_cfg.id, out.id);
        assert_eq!(m.open_stream_count(), 1);
        let _ = m.take_effects();
        let patch = m
            .set_audio_patch(&AudioPatch { source_port_config_ids: vec![mix_cfg.id], sink_port_config_ids: vec![speaker_cfg], ..Default::default() })
            .unwrap();
        assert_eq!(patch.id, 1);
        // 10 ms at 48000 = 480 frames -> multiple of 16 -> 480
        assert_eq!(patch.minimum_stream_buffer_size_frames, 480);
        assert_eq!(patch.latencies_ms, vec![NOMINAL_LATENCY_MS]);
        let fx = m.take_effects();
        assert_eq!(fx.len(), 1);
        match &fx[0] {
            ModuleEffect::StreamConnectedDevices { port_config_id, devices } => {
                assert_eq!(*port_config_id, mix_cfg.id);
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].type_.type_, audio_device_type::OUT_SPEAKER);
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(m.get_audio_patches().len(), 1);
        // the patch pins its configs
        assert_eq!(m.reset_audio_port_config(mix_cfg.id).unwrap_err().code(), ex::ILLEGAL_STATE);
        // update the patch to the headset: not connected yet -> no config for it
        assert_eq!(
            m.set_audio_patch(&AudioPatch { id: 99, source_port_config_ids: vec![mix_cfg.id], sink_port_config_ids: vec![speaker_cfg], ..Default::default() })
                .unwrap_err()
                .code(),
            ex::ILLEGAL_ARGUMENT
        );
        // reset: the stream is told it is disconnected
        m.reset_audio_patch(patch.id).unwrap();
        let fx = m.take_effects();
        assert_eq!(fx, vec![ModuleEffect::StreamConnectedDevices { port_config_id: mix_cfg.id, devices: vec![] }]);
        assert!(m.get_audio_patches().is_empty());
        assert_eq!(m.reset_audio_patch(patch.id).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // a stream opened on a patched config starts connected
        let patch2 = m
            .set_audio_patch(&AudioPatch { source_port_config_ids: vec![mix_cfg.id], sink_port_config_ids: vec![speaker_cfg], ..Default::default() })
            .unwrap();
        assert_eq!(patch2.id, 2);
        m.unregister_stream(mix_cfg.id);
        let p = m.prepare_stream(mix_cfg.id, 1024, false, false, false).unwrap();
        assert_eq!(p.connected_devices.len(), 1);
    }

    #[test]
    fn patch_validation() {
        let mut m = core();
        let (_, mix_cfg) = out_config(&mut m);
        let mic_cfg = 2;
        let bad = |m: &mut ModuleCore, src: Vec<i32>, sink: Vec<i32>| m.set_audio_patch(&AudioPatch { source_port_config_ids: src, sink_port_config_ids: sink, ..Default::default() });
        assert_eq!(bad(&mut m, vec![], vec![1]).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(bad(&mut m, vec![mix_cfg.id], vec![]).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert!(bad(&mut m, vec![mix_cfg.id, mix_cfg.id], vec![1]).is_err());
        assert!(bad(&mut m, vec![mix_cfg.id], vec![1, 1]).is_err());
        assert!(bad(&mut m, vec![555], vec![1]).is_err());
        assert!(bad(&mut m, vec![mix_cfg.id], vec![555]).is_err());
        // no route from the output mix port to the microphone
        assert_eq!(bad(&mut m, vec![mix_cfg.id], vec![mic_cfg]).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
    }

    #[test]
    fn stream_open_rules() {
        let mut m = core();
        let (out, cfg) = out_config(&mut m);
        // too small: 10 ms at 48 kHz is 480 frames
        assert_eq!(m.prepare_stream(cfg.id, 479, false, false, false).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert!(m.prepare_stream(cfg.id, 480, false, false, false).is_ok());
        assert!(m.prepare_stream(cfg.id, 0, false, false, false).is_err());
        assert!(m.prepare_stream(cfg.id, -3, false, false, false).is_err());
        // wrong direction
        assert_eq!(m.prepare_stream(cfg.id, 480, true, false, false).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // a device port config is not a mix port
        assert_eq!(m.prepare_stream(1, 480, false, false, false).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // unknown config
        assert_eq!(m.prepare_stream(404, 480, false, false, false).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // too large
        assert!(m.prepare_stream(cfg.id, 1 << 29, false, false, false).is_err());
        // one stream per port config
        m.register_stream(cfg.id, out.id);
        assert_eq!(m.prepare_stream(cfg.id, 480, false, false, false).unwrap_err().code(), ex::ILLEGAL_STATE);
        assert_eq!(m.reset_audio_port_config(cfg.id).unwrap_err().code(), ex::ILLEGAL_STATE, "a stream is open on it");
        m.unregister_stream(cfg.id);
        // input
        let inp = port_named(&m, "primary input");
        let (ok, icfg) = m.set_audio_port_config(&mix_request(&inp, 14, 16000, pcm_type::INT_16_BIT, AudioChannelLayout::mono())).unwrap();
        assert!(ok);
        let p = m.prepare_stream(icfg.id, 320, true, false, false).unwrap();
        assert!(p.is_input);
        assert_eq!(p.frame_size, 2);
        assert_eq!(m.prepare_stream(icfg.id, 320, false, false, false).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // max open stream count of the input port is 0 = unlimited
        m.register_stream(icfg.id, inp.id);
    }

    #[test]
    fn nominal_buffer_sizes() {
        // Module::calculateBufferSizeFramesForPcm
        assert_eq!(calculate_buffer_size_frames_for_pcm(10, 48000), 480);
        assert_eq!(calculate_buffer_size_frames_for_pcm(10, 44100), 448); // 441 -> 448
        assert_eq!(calculate_buffer_size_frames_for_pcm(5, 8000), 48); // 40 -> 48
        assert_eq!(calculate_buffer_size_frames_for_pcm(20, 48000), 1024); // 960 > 512 at >= 44100: power of two
        assert_eq!(calculate_buffer_size_frames_for_pcm(20, 16000), 320);
    }

    #[test]
    fn external_device_connection_lifecycle() {
        let mut m = core();
        let headset = port_named(&m, "Wired Headset");
        let mut req = AudioPort { id: headset.id, ..Default::default() };
        req.ext = AudioPortExt::Device(AudioPortDeviceExt {
            device: AudioDevice {
                type_: AudioDeviceDescription { type_: audio_device_type::OUT_HEADSET, connection: connection::ANALOG.into() },
                address: AudioDeviceAddress::Id("addr1".into()),
            },
            ..Default::default()
        });
        // the speaker is permanently attached: refused
        let mut sp = req.clone();
        sp.id = 1;
        assert_eq!(m.connect_external_device(&sp).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(m.connect_external_device(&AudioPort { id: 77, ..Default::default() }).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // a mix port is not a device port
        assert!(m.connect_external_device(&AudioPort { id: 5, ..Default::default() }).is_err());
        let connected = m.connect_external_device(&req).unwrap();
        assert_eq!(connected.id, 7);
        assert_eq!(connected.name, "Wired Headset");
        assert_eq!(connected.ext.device().unwrap().device.address, AudioDeviceAddress::Id("addr1".into()));
        assert_eq!(connected.profiles.len(), 2, "the standard 16 and 24 bit profiles");
        assert_eq!(m.get_audio_port(7).unwrap(), connected);
        let fx = m.take_effects();
        assert!(matches!(&fx[0], ModuleEffect::ExternalDeviceConnectionChanged { connected: true, port } if port.id == 7));
        // routes: the output mix port can now go to the connected port too
        let routes = m.get_audio_routes();
        assert!(routes.iter().any(|r| r.sink_port_id == 7 && r.source_port_ids == vec![5]));
        // the same device twice is an error; connecting the connected port is refused
        assert_eq!(m.connect_external_device(&req).unwrap_err().code(), ex::ILLEGAL_STATE, "the same device is already connected");
        assert_eq!(m.connect_external_device(&AudioPort { id: 7, ..req.clone() }).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // configure the connected port, then it cannot be disconnected until the config is reset
        let (applied, cfg) = m.set_audio_port_config(&AudioPortConfig { port_id: 7, ..Default::default() }).unwrap();
        assert!(!applied, "not fully specified");
        let (applied, cfg2) = m
            .set_audio_port_config(&AudioPortConfig {
                port_id: 7,
                sample_rate: Some(Int { value: 48000 }),
                channel_mask: Some(AudioChannelLayout::stereo()),
                format: Some(AudioFormatDescription::pcm(pcm_type::INT_16_BIT)),
                flags: Some(AudioIoFlags::Output(0)),
                ..Default::default()
            })
            .unwrap();
        assert!(applied);
        let _ = cfg;
        assert_eq!(m.disconnect_external_device(7).unwrap_err().code(), ex::ILLEGAL_STATE);
        m.reset_audio_port_config(cfg2.id).unwrap();
        m.prepare_to_disconnect_external_device(7).unwrap();
        m.disconnect_external_device(7).unwrap();
        assert!(m.get_audio_port(7).is_err());
        assert!(m.get_audio_routes().iter().all(|r| r.sink_port_id != 7 && !r.source_port_ids.contains(&7)));
        let fx = m.take_effects();
        assert!(matches!(fx.last().unwrap(), ModuleEffect::ExternalDeviceConnectionChanged { connected: false, port } if port.id == 7));
        assert_eq!(m.disconnect_external_device(7).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(m.disconnect_external_device(1).unwrap_err().code(), ex::ILLEGAL_ARGUMENT, "not a connected port");
        assert!(m.prepare_to_disconnect_external_device(5).is_err());
        // it can be connected again (a new id)
        assert_eq!(m.connect_external_device(&req).unwrap().id, 9);
    }

    #[test]
    fn mute_volume_and_modes() {
        let mut m = core();
        assert!(!m.get_master_mute());
        m.set_master_mute(true).unwrap();
        assert!(m.get_master_mute());
        assert_eq!(m.get_master_volume(), 1.0);
        m.set_master_volume(0.25).unwrap();
        assert_eq!(m.get_master_volume(), 0.25);
        assert_eq!(m.set_master_volume(1.5).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(m.set_master_volume(-0.1).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(m.get_master_volume(), 0.25);
        assert_eq!(m.take_effects(), vec![ModuleEffect::MasterMute(true), ModuleEffect::MasterVolume(0.25)]);
        m.set_mic_mute(true).unwrap();
        assert!(m.get_mic_mute());
        for mode in [0, 1, 2, 3, 4] {
            m.update_audio_mode(mode).unwrap();
        }
        assert_eq!(m.update_audio_mode(5).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        assert_eq!(m.update_audio_mode(-1).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // debug
        m.set_module_debug(ModuleDebug { simulate_device_connections: false, stream_transient_state_delay_ms: 10 }).unwrap();
        assert_eq!(m.set_module_debug(ModuleDebug { simulate_device_connections: false, stream_transient_state_delay_ms: -1 }).unwrap_err().code(), ex::ILLEGAL_ARGUMENT);
        // simulateDeviceConnections suppresses the hardware effects
        m.set_module_debug(ModuleDebug { simulate_device_connections: true, stream_transient_state_delay_ms: 0 }).unwrap();
        m.set_master_mute(false).unwrap();
        assert!(m.take_effects().is_empty());
        // mmap: none supported -> a single NEVER entry
        let mm = m.get_mmap_policy_infos(1);
        assert_eq!(mm.len(), 1);
        assert_eq!(mm[0].mmap_policy, audio_mmap_policy::NEVER);
    }

    #[test]
    fn gain_config_validates_and_notifies() {
        let mut cfg = ModuleConfig::primary();
        // give the speaker a gain: -60 dB .. 0 dB in 1 dB steps (millibels)
        cfg.ports[0].gains.push(AudioGain { min_value: -6000, max_value: 0, step_value: 100, default_value: 0, ..Default::default() });
        let mut m = ModuleCore::new(cfg);
        let _ = m.take_effects();
        let g = |v: i32| AudioGainConfig { index: 0, values: vec![v], ..Default::default() };
        let req = |gain| AudioPortConfig { id: 1, gain: Some(gain), ..Default::default() };
        // index out of range
        assert!(m.set_audio_port_config(&AudioPortConfig { id: 1, gain: Some(AudioGainConfig { index: 3, values: vec![0], ..Default::default() }), ..Default::default() }).is_err());
        // value out of range
        assert!(m.set_audio_port_config(&req(g(100))).is_err());
        assert!(m.set_audio_port_config(&req(g(-7000))).is_err());
        // -20 dB root power: 10^(-2000/2000) = 0.1
        m.set_audio_port_config(&req(g(-2000))).ok();
        let fx = m.take_effects();
        let gains: Vec<f32> = fx.iter().filter_map(|e| if let ModuleEffect::StreamGain { gain, .. } = e { Some(*gain) } else { None }).collect();
        // the dynamic device config may refuse the rest of the request, but the gain was accepted first when valid
        for gn in gains {
            assert!((gn - 0.1).abs() < 1e-5, "{gn}");
        }
    }

    #[test]
    fn frame_sizes() {
        let f16 = AudioFormatDescription::pcm(pcm_type::INT_16_BIT);
        assert_eq!(frame_size_in_bytes(&f16, &AudioChannelLayout::stereo()), 4);
        assert_eq!(frame_size_in_bytes(&AudioFormatDescription::pcm(pcm_type::INT_24_BIT), &AudioChannelLayout::stereo()), 6);
        assert_eq!(frame_size_in_bytes(&AudioFormatDescription::pcm(pcm_type::FLOAT_32_BIT), &AudioChannelLayout::mono()), 4);
        assert_eq!(frame_size_in_bytes(&AudioFormatDescription::default(), &AudioChannelLayout::stereo()), 0);
        assert_eq!(frame_size_in_bytes(&f16, &AudioChannelLayout::default()), 0);
        assert_eq!(frame_size_in_bytes(&AudioFormatDescription::encoded("audio/mpeg"), &AudioChannelLayout::stereo()), 1);
        assert_eq!(frame_count_from_duration_ms(20, 44100), 882);
    }
}
