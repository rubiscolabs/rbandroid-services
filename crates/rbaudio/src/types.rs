//! The AIDL parcelables of the audio HAL, hand-written from `hardware/interfaces/audio/aidl` and
//! `system/hardware/interfaces/media/aidl/android/media/audio/common` (android16-qpr2-release).
//!
//! Naming follows the AIDL (snake_case fields). Enums are plain `i32`s with constant modules
//! (the HAL moves a lot of them around untouched). Unions are Rust enums; the *default* is the first field,
//! like the generated C++ classes (`AudioChannelLayout{}` is `none = 0`).
//!
//! See [`crate::wire`] for the conventions every `Aidl::write/read` follows.

use crate::wire::*;
use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel};
use std::os::fd::OwnedFd;

// ====================================================================== enum constants

pub mod audio_format_type {
    pub const DEFAULT: i8 = 0;
    pub const NON_PCM: i8 = 0;
    pub const PCM: i8 = 1;
    pub const SYS_RESERVED_INVALID: i8 = -1;
}
pub mod pcm_type {
    pub const UINT_8_BIT: i8 = 0;
    pub const DEFAULT: i8 = 0;
    pub const INT_16_BIT: i8 = 1;
    pub const INT_32_BIT: i8 = 2;
    pub const FIXED_Q_8_24: i8 = 3;
    pub const FLOAT_32_BIT: i8 = 4;
    pub const INT_24_BIT: i8 = 5;
}
/// `AudioDeviceType` (values from AudioDeviceType.aidl).
pub mod audio_device_type {
    pub const NONE: i32 = 0;
    pub const IN_DEFAULT: i32 = 1;
    pub const IN_ACCESSORY: i32 = 2;
    pub const IN_AFE_PROXY: i32 = 3;
    pub const IN_DEVICE: i32 = 4;
    pub const IN_ECHO_REFERENCE: i32 = 5;
    pub const IN_FM_TUNER: i32 = 6;
    pub const IN_HEADSET: i32 = 7;
    pub const IN_LOOPBACK: i32 = 8;
    pub const IN_MICROPHONE: i32 = 9;
    pub const IN_MICROPHONE_BACK: i32 = 10;
    pub const IN_SUBMIX: i32 = 11;
    pub const IN_TELEPHONY_RX: i32 = 12;
    pub const IN_TV_TUNER: i32 = 13;
    pub const IN_DOCK: i32 = 14;
    pub const OUT_DEFAULT: i32 = 129;
    pub const OUT_ACCESSORY: i32 = 130;
    pub const OUT_AFE_PROXY: i32 = 131;
    pub const OUT_CARKIT: i32 = 132;
    pub const OUT_DEVICE: i32 = 133;
    pub const OUT_ECHO_CANCELLER: i32 = 134;
    pub const OUT_FM: i32 = 135;
    pub const OUT_HEADPHONE: i32 = 136;
    pub const OUT_HEADSET: i32 = 137;
    pub const OUT_HEARING_AID: i32 = 138;
    pub const OUT_LINE_AUX: i32 = 139;
    pub const OUT_SPEAKER: i32 = 140;
    pub const OUT_SPEAKER_EARPIECE: i32 = 141;
    pub const OUT_SPEAKER_SAFE: i32 = 142;
    pub const OUT_SUBMIX: i32 = 143;
    pub const OUT_TELEPHONY_TX: i32 = 144;
    pub const OUT_DOCK: i32 = 145;
    pub const OUT_BROADCAST: i32 = 146;
    pub const OUT_MULTICHANNEL_GROUP: i32 = 147;
}
pub mod connection {
    pub const ANALOG: &str = "analog";
    pub const BT_A2DP: &str = "bt-a2dp";
    pub const BT_LE: &str = "bt-le";
    pub const BT_SCO: &str = "bt-sco";
    pub const BUS: &str = "bus";
    pub const HDMI: &str = "hdmi";
    pub const HDMI_ARC: &str = "hdmi-arc";
    pub const HDMI_EARC: &str = "hdmi-earc";
    pub const IP_V4: &str = "ip-v4";
    pub const SPDIF: &str = "spdif";
    pub const WIRELESS: &str = "wireless";
    pub const USB: &str = "usb";
    pub const VIRTUAL: &str = "virtual";
}
/// Bit *positions* in `AudioIoFlags.output` (`AudioOutputFlags`).
pub mod output_flags {
    pub const DIRECT: i32 = 0;
    pub const PRIMARY: i32 = 1;
    pub const FAST: i32 = 2;
    pub const DEEP_BUFFER: i32 = 3;
    pub const COMPRESS_OFFLOAD: i32 = 4;
    pub const NON_BLOCKING: i32 = 5;
    pub const HW_AV_SYNC: i32 = 6;
    pub const TTS: i32 = 7;
    pub const RAW: i32 = 8;
    pub const SYNC: i32 = 9;
    pub const IEC958_NONAUDIO: i32 = 10;
    pub const DIRECT_PCM: i32 = 11;
    pub const MMAP_NOIRQ: i32 = 12;
    pub const VOIP_RX: i32 = 13;
    pub const INCALL_MUSIC: i32 = 14;
    pub const GAPLESS_OFFLOAD: i32 = 15;
    pub const SPATIALIZER: i32 = 16;
    pub const ULTRASOUND: i32 = 17;
    pub const BIT_PERFECT: i32 = 18;
}
/// Bit *positions* in `AudioIoFlags.input` (`AudioInputFlags`).
pub mod input_flags {
    pub const FAST: i32 = 0;
    pub const HW_HOTWORD: i32 = 1;
    pub const RAW: i32 = 2;
    pub const SYNC: i32 = 3;
    pub const MMAP_NOIRQ: i32 = 4;
    pub const VOIP_TX: i32 = 5;
    pub const HW_AV_SYNC: i32 = 6;
    pub const DIRECT: i32 = 7;
    pub const ULTRASOUND: i32 = 8;
    pub const HOTWORD_TAP: i32 = 9;
    pub const HW_LOOKBACK: i32 = 10;
}
pub mod audio_mode {
    pub const SYS_RESERVED_INVALID: i32 = -2;
    pub const SYS_RESERVED_CURRENT: i32 = -1;
    pub const NORMAL: i32 = 0;
    pub const RINGTONE: i32 = 1;
    pub const IN_CALL: i32 = 2;
    pub const IN_COMMUNICATION: i32 = 3;
    pub const CALL_SCREEN: i32 = 4;
    pub const SYS_RESERVED_CALL_REDIRECT: i32 = 5;
    pub const SYS_RESERVED_COMMUNICATION_REDIRECT: i32 = 6;
}
pub mod audio_mmap_policy {
    pub const UNSPECIFIED: i32 = 0;
    pub const NEVER: i32 = 1;
    pub const AUTO: i32 = 2;
    pub const ALWAYS: i32 = 3;
}
pub mod audio_source {
    pub const SYS_RESERVED_INVALID: i32 = -1;
    pub const DEFAULT: i32 = 0;
}
pub mod audio_usage {
    pub const INVALID: i32 = -1;
    pub const UNKNOWN: i32 = 0;
}
pub mod audio_content_type {
    pub const UNKNOWN: i32 = 0;
}
pub mod audio_stream_type {
    pub const INVALID: i32 = -2;
    pub const SYS_RESERVED_DEFAULT: i32 = -1;
    pub const VOICE_CALL: i32 = 0;
    pub const SYSTEM: i32 = 1;
    pub const RING: i32 = 2;
    pub const MUSIC: i32 = 3;
    pub const ALARM: i32 = 4;
    pub const NOTIFICATION: i32 = 5;
    pub const BLUETOOTH_SCO: i32 = 6;
    pub const ENFORCED_AUDIBLE: i32 = 7;
    pub const DTMF: i32 = 8;
    pub const TTS: i32 = 9;
    pub const ACCESSIBILITY: i32 = 10;
    pub const ASSISTANT: i32 = 11;
    pub const SYS_RESERVED_REROUTING: i32 = 12;
    pub const SYS_RESERVED_PATCH: i32 = 13;
    pub const CALL_ASSISTANT: i32 = 14;
}
pub mod ex {
    //! `binder::Status` exception codes used by the HAL (`EX_*`).
    pub const ILLEGAL_ARGUMENT: i32 = rbbinder::status::EX_ILLEGAL_ARGUMENT;
    pub const ILLEGAL_STATE: i32 = rbbinder::status::EX_ILLEGAL_STATE;
    pub const UNSUPPORTED_OPERATION: i32 = rbbinder::status::EX_UNSUPPORTED_OPERATION;
}

// ====================================================================== android.media.audio.common

/// `AudioFormatDescription { AudioFormatType type = DEFAULT; PcmType pcm = DEFAULT; @utf8InCpp String encoding; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioFormatDescription {
    pub type_: i8,
    pub pcm: i8,
    pub encoding: String,
}

impl AudioFormatDescription {
    pub fn pcm(pcm: i8) -> Self {
        AudioFormatDescription { type_: audio_format_type::PCM, pcm, encoding: String::new() }
    }
    pub fn encoded(encoding: &str) -> Self {
        AudioFormatDescription { type_: audio_format_type::NON_PCM, pcm: pcm_type::DEFAULT, encoding: encoding.to_string() }
    }
    pub fn is_default(&self) -> bool {
        *self == AudioFormatDescription::default()
    }
}

impl Aidl for AudioFormatDescription {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i8(self.type_);
            p.write_i8(self.pcm);
            p.write_str16(&self.encoding);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.type_ = p.read_i8()?;
            }
            if more(p) {
                v.pcm = p.read_i8()?;
            }
            if more(p) {
                v.encoding = p.read_str16()?;
            }
            Ok(v)
        })
    }
}

/// `union AudioChannelLayout { int none = 0; int invalid = 0; int indexMask; int layoutMask; int voiceMask; }`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioChannelLayout {
    None(i32),
    Invalid(i32),
    IndexMask(i32),
    LayoutMask(i32),
    VoiceMask(i32),
}

impl Default for AudioChannelLayout {
    fn default() -> Self {
        AudioChannelLayout::None(0)
    }
}

impl AudioChannelLayout {
    pub const LAYOUT_MONO: i32 = 1;
    pub const LAYOUT_STEREO: i32 = 1 | 2;
    pub const INDEX_MASK_1: i32 = 1;
    pub const INDEX_MASK_2: i32 = 3;
    pub const LAYOUT_FRONT_BACK: i32 = (1 << 2) | (1 << 8);

    pub fn tag(&self) -> i32 {
        match self {
            AudioChannelLayout::None(_) => 0,
            AudioChannelLayout::Invalid(_) => 1,
            AudioChannelLayout::IndexMask(_) => 2,
            AudioChannelLayout::LayoutMask(_) => 3,
            AudioChannelLayout::VoiceMask(_) => 4,
        }
    }
    pub fn value(&self) -> i32 {
        match *self {
            AudioChannelLayout::None(v)
            | AudioChannelLayout::Invalid(v)
            | AudioChannelLayout::IndexMask(v)
            | AudioChannelLayout::LayoutMask(v)
            | AudioChannelLayout::VoiceMask(v) => v,
        }
    }
    /// `getChannelCount` (Utils.h): popcount of the mask; 0 for none/invalid.
    pub fn channel_count(&self) -> usize {
        match self {
            AudioChannelLayout::None(_) | AudioChannelLayout::Invalid(_) => 0,
            _ => self.value().count_ones() as usize,
        }
    }
    pub fn layout(mask: i32) -> Self {
        AudioChannelLayout::LayoutMask(mask)
    }
    pub fn stereo() -> Self {
        AudioChannelLayout::LayoutMask(Self::LAYOUT_STEREO)
    }
    pub fn mono() -> Self {
        AudioChannelLayout::LayoutMask(Self::LAYOUT_MONO)
    }
}

impl Aidl for AudioChannelLayout {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.tag());
        p.write_i32(self.value());
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        let tag = p.read_i32()?;
        let v = p.read_i32()?;
        Ok(match tag {
            0 => AudioChannelLayout::None(v),
            1 => AudioChannelLayout::Invalid(v),
            2 => AudioChannelLayout::IndexMask(v),
            3 => AudioChannelLayout::LayoutMask(v),
            4 => AudioChannelLayout::VoiceMask(v),
            _ => return Err(BAD_VALUE),
        })
    }
}

/// `AudioDeviceDescription { AudioDeviceType type = NONE; @utf8InCpp String connection; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioDeviceDescription {
    pub type_: i32,
    pub connection: String,
}

impl Aidl for AudioDeviceDescription {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.type_);
            p.write_str16(&self.connection);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.type_ = p.read_i32()?;
            }
            if more(p) {
                v.connection = p.read_str16()?;
            }
            Ok(v)
        })
    }
}

/// `union AudioDeviceAddress { @utf8InCpp String id; byte[] mac; byte[] ipv4; int[] ipv6; int[] alsa; }`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioDeviceAddress {
    Id(String),
    Mac(Vec<u8>),
    Ipv4(Vec<u8>),
    Ipv6(Vec<i32>),
    Alsa(Vec<i32>),
}

impl Default for AudioDeviceAddress {
    fn default() -> Self {
        AudioDeviceAddress::Id(String::new())
    }
}

impl Aidl for AudioDeviceAddress {
    fn write(&self, p: &mut Parcel) {
        match self {
            AudioDeviceAddress::Id(s) => {
                p.write_i32(0);
                p.write_str16(s);
            }
            AudioDeviceAddress::Mac(b) => {
                p.write_i32(1);
                write_bytes(p, b);
            }
            AudioDeviceAddress::Ipv4(b) => {
                p.write_i32(2);
                write_bytes(p, b);
            }
            AudioDeviceAddress::Ipv6(v) => {
                p.write_i32(3);
                write_ints(p, v);
            }
            AudioDeviceAddress::Alsa(v) => {
                p.write_i32(4);
                write_ints(p, v);
            }
        }
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(match p.read_i32()? {
            0 => AudioDeviceAddress::Id(p.read_str16()?),
            1 => AudioDeviceAddress::Mac(read_bytes(p)?),
            2 => AudioDeviceAddress::Ipv4(read_bytes(p)?),
            3 => AudioDeviceAddress::Ipv6(read_ints(p)?),
            4 => AudioDeviceAddress::Alsa(read_ints(p)?),
            _ => return Err(BAD_VALUE),
        })
    }
}

/// `AudioDevice { AudioDeviceDescription type; AudioDeviceAddress address; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioDevice {
    pub type_: AudioDeviceDescription,
    pub address: AudioDeviceAddress,
}

impl Aidl for AudioDevice {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_obj(p, &self.type_);
            write_obj(p, &self.address);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.type_ = read_obj(p)?;
            }
            if more(p) {
                v.address = read_obj(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioProfile { @utf8InCpp String name; AudioFormatDescription format; AudioChannelLayout[] channelMasks; int[] sampleRates;
/// AudioEncapsulationType encapsulationType = NONE; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioProfile {
    pub name: String,
    pub format: AudioFormatDescription,
    pub channel_masks: Vec<AudioChannelLayout>,
    pub sample_rates: Vec<i32>,
    pub encapsulation_type: i32,
}

impl Aidl for AudioProfile {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_str16(&self.name);
            write_obj(p, &self.format);
            write_vec(p, &self.channel_masks);
            write_ints(p, &self.sample_rates);
            p.write_i32(self.encapsulation_type);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.name = p.read_str16()?;
            }
            if more(p) {
                v.format = read_obj(p)?;
            }
            if more(p) {
                v.channel_masks = read_vec(p)?;
            }
            if more(p) {
                v.sample_rates = read_ints(p)?;
            }
            if more(p) {
                v.encapsulation_type = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `union AudioIoFlags { int input; int output; }` (the ints are bit masks, bit position = enum value).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioIoFlags {
    Input(i32),
    Output(i32),
}

impl Default for AudioIoFlags {
    fn default() -> Self {
        AudioIoFlags::Input(0)
    }
}

impl AudioIoFlags {
    pub fn is_input(&self) -> bool {
        matches!(self, AudioIoFlags::Input(_))
    }
    pub fn mask(&self) -> i32 {
        match *self {
            AudioIoFlags::Input(m) | AudioIoFlags::Output(m) => m,
        }
    }
    /// `isBitPositionFlagSet(mask, position)` for an output/input flag position.
    pub fn has(&self, position: i32) -> bool {
        (self.mask() >> position) & 1 != 0
    }
    pub fn has_mmap(&self) -> bool {
        match self {
            AudioIoFlags::Input(_) => self.has(input_flags::MMAP_NOIRQ),
            AudioIoFlags::Output(_) => self.has(output_flags::MMAP_NOIRQ),
        }
    }
}

impl Aidl for AudioIoFlags {
    fn write(&self, p: &mut Parcel) {
        match *self {
            AudioIoFlags::Input(m) => {
                p.write_i32(0);
                p.write_i32(m);
            }
            AudioIoFlags::Output(m) => {
                p.write_i32(1);
                p.write_i32(m);
            }
        }
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        let tag = p.read_i32()?;
        let m = p.read_i32()?;
        match tag {
            0 => Ok(AudioIoFlags::Input(m)),
            1 => Ok(AudioIoFlags::Output(m)),
            _ => Err(BAD_VALUE),
        }
    }
}

/// `makeBitPositionFlagMask`.
pub fn bit_mask(positions: &[i32]) -> i32 {
    positions.iter().fold(0, |m, p| m | (1 << p))
}

/// `ExtraAudioDescriptor { AudioStandard standard = NONE; byte[] audioDescriptor; AudioEncapsulationType encapsulationType = NONE; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ExtraAudioDescriptor {
    pub standard: i32,
    pub audio_descriptor: Vec<u8>,
    pub encapsulation_type: i32,
}

impl Aidl for ExtraAudioDescriptor {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.standard);
            write_bytes(p, &self.audio_descriptor);
            p.write_i32(self.encapsulation_type);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.standard = p.read_i32()?;
            }
            if more(p) {
                v.audio_descriptor = read_bytes(p)?;
            }
            if more(p) {
                v.encapsulation_type = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `AudioGain { int mode; AudioChannelLayout channelMask; int minValue, maxValue, defaultValue, stepValue, minRampMs,
/// maxRampMs; boolean useForVolume; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioGain {
    pub mode: i32,
    pub channel_mask: AudioChannelLayout,
    pub min_value: i32,
    pub max_value: i32,
    pub default_value: i32,
    pub step_value: i32,
    pub min_ramp_ms: i32,
    pub max_ramp_ms: i32,
    pub use_for_volume: bool,
}

impl Aidl for AudioGain {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.mode);
            write_obj(p, &self.channel_mask);
            p.write_i32(self.min_value);
            p.write_i32(self.max_value);
            p.write_i32(self.default_value);
            p.write_i32(self.step_value);
            p.write_i32(self.min_ramp_ms);
            p.write_i32(self.max_ramp_ms);
            p.write_bool(self.use_for_volume);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.mode = p.read_i32()?;
            }
            if more(p) {
                v.channel_mask = read_obj(p)?;
            }
            if more(p) {
                v.min_value = p.read_i32()?;
            }
            if more(p) {
                v.max_value = p.read_i32()?;
            }
            if more(p) {
                v.default_value = p.read_i32()?;
            }
            if more(p) {
                v.step_value = p.read_i32()?;
            }
            if more(p) {
                v.min_ramp_ms = p.read_i32()?;
            }
            if more(p) {
                v.max_ramp_ms = p.read_i32()?;
            }
            if more(p) {
                v.use_for_volume = p.read_bool()?;
            }
            Ok(v)
        })
    }
}

/// `AudioGainConfig { int index; int mode; AudioChannelLayout channelMask; int[] values; int rampDurationMs; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioGainConfig {
    pub index: i32,
    pub mode: i32,
    pub channel_mask: AudioChannelLayout,
    pub values: Vec<i32>,
    pub ramp_duration_ms: i32,
}

impl Aidl for AudioGainConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.index);
            p.write_i32(self.mode);
            write_obj(p, &self.channel_mask);
            write_ints(p, &self.values);
            p.write_i32(self.ramp_duration_ms);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.index = p.read_i32()?;
            }
            if more(p) {
                v.mode = p.read_i32()?;
            }
            if more(p) {
                v.channel_mask = read_obj(p)?;
            }
            if more(p) {
                v.values = read_ints(p)?;
            }
            if more(p) {
                v.ramp_duration_ms = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `AudioPortDeviceExt { AudioDevice device; int flags; AudioFormatDescription[] encodedFormats; int encapsulationModes;
/// int encapsulationMetadataTypes; @nullable AudioChannelLayout speakerLayout; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioPortDeviceExt {
    pub device: AudioDevice,
    pub flags: i32,
    pub encoded_formats: Vec<AudioFormatDescription>,
    pub encapsulation_modes: i32,
    pub encapsulation_metadata_types: i32,
    pub speaker_layout: Option<AudioChannelLayout>,
}

impl AudioPortDeviceExt {
    pub const FLAG_INDEX_DEFAULT_DEVICE: i32 = 0;
}

impl Aidl for AudioPortDeviceExt {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_obj(p, &self.device);
            p.write_i32(self.flags);
            write_vec(p, &self.encoded_formats);
            p.write_i32(self.encapsulation_modes);
            p.write_i32(self.encapsulation_metadata_types);
            write_opt(p, &self.speaker_layout);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.device = read_obj(p)?;
            }
            if more(p) {
                v.flags = p.read_i32()?;
            }
            if more(p) {
                v.encoded_formats = read_vec(p)?;
            }
            if more(p) {
                v.encapsulation_modes = p.read_i32()?;
            }
            if more(p) {
                v.encapsulation_metadata_types = p.read_i32()?;
            }
            if more(p) {
                v.speaker_layout = read_opt(p)?;
            }
            Ok(v)
        })
    }
}

/// `union AudioPortMixExtUseCase { boolean unspecified; AudioStreamType stream; AudioSource source; }`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPortMixExtUseCase {
    Unspecified(bool),
    Stream(i32),
    Source(i32),
}

impl Default for AudioPortMixExtUseCase {
    fn default() -> Self {
        AudioPortMixExtUseCase::Unspecified(false)
    }
}

impl Aidl for AudioPortMixExtUseCase {
    fn write(&self, p: &mut Parcel) {
        match *self {
            AudioPortMixExtUseCase::Unspecified(b) => {
                p.write_i32(0);
                p.write_bool(b);
            }
            AudioPortMixExtUseCase::Stream(s) => {
                p.write_i32(1);
                p.write_i32(s);
            }
            AudioPortMixExtUseCase::Source(s) => {
                p.write_i32(2);
                p.write_i32(s);
            }
        }
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        let tag = p.read_i32()?;
        let v = p.read_i32()?;
        Ok(match tag {
            0 => AudioPortMixExtUseCase::Unspecified(v != 0),
            1 => AudioPortMixExtUseCase::Stream(v),
            2 => AudioPortMixExtUseCase::Source(v),
            _ => return Err(BAD_VALUE),
        })
    }
}

/// `AudioPortMixExt { int handle; AudioPortMixExtUseCase usecase; int maxOpenStreamCount; int maxActiveStreamCount;
/// int recommendedMuteDurationMs; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioPortMixExt {
    pub handle: i32,
    pub usecase: AudioPortMixExtUseCase,
    pub max_open_stream_count: i32,
    pub max_active_stream_count: i32,
    pub recommended_mute_duration_ms: i32,
}

impl Aidl for AudioPortMixExt {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.handle);
            write_obj(p, &self.usecase);
            p.write_i32(self.max_open_stream_count);
            p.write_i32(self.max_active_stream_count);
            p.write_i32(self.recommended_mute_duration_ms);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.handle = p.read_i32()?;
            }
            if more(p) {
                v.usecase = read_obj(p)?;
            }
            if more(p) {
                v.max_open_stream_count = p.read_i32()?;
            }
            if more(p) {
                v.max_active_stream_count = p.read_i32()?;
            }
            if more(p) {
                v.recommended_mute_duration_ms = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `union AudioPortExt { boolean unspecified; AudioPortDeviceExt device; AudioPortMixExt mix; int session; }`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioPortExt {
    Unspecified(bool),
    Device(AudioPortDeviceExt),
    Mix(AudioPortMixExt),
    Session(i32),
}

impl Default for AudioPortExt {
    fn default() -> Self {
        AudioPortExt::Unspecified(false)
    }
}

impl AudioPortExt {
    pub fn device(&self) -> Option<&AudioPortDeviceExt> {
        match self {
            AudioPortExt::Device(d) => Some(d),
            _ => None,
        }
    }
    pub fn mix(&self) -> Option<&AudioPortMixExt> {
        match self {
            AudioPortExt::Mix(m) => Some(m),
            _ => None,
        }
    }
    pub fn tag(&self) -> i32 {
        match self {
            AudioPortExt::Unspecified(_) => 0,
            AudioPortExt::Device(_) => 1,
            AudioPortExt::Mix(_) => 2,
            AudioPortExt::Session(_) => 3,
        }
    }
}

impl Aidl for AudioPortExt {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.tag());
        match self {
            AudioPortExt::Unspecified(b) => p.write_bool(*b),
            AudioPortExt::Device(d) => write_obj(p, d),
            AudioPortExt::Mix(m) => write_obj(p, m),
            AudioPortExt::Session(s) => p.write_i32(*s),
        }
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(match p.read_i32()? {
            0 => AudioPortExt::Unspecified(p.read_bool()?),
            1 => AudioPortExt::Device(read_obj(p)?),
            2 => AudioPortExt::Mix(read_obj(p)?),
            3 => AudioPortExt::Session(p.read_i32()?),
            _ => return Err(BAD_VALUE),
        })
    }
}

/// `AudioPort { int id; @utf8InCpp String name; AudioProfile[] profiles; AudioIoFlags flags;
/// ExtraAudioDescriptor[] extraAudioDescriptors; AudioGain[] gains; AudioPortExt ext; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioPort {
    pub id: i32,
    pub name: String,
    pub profiles: Vec<AudioProfile>,
    pub flags: AudioIoFlags,
    pub extra_audio_descriptors: Vec<ExtraAudioDescriptor>,
    pub gains: Vec<AudioGain>,
    pub ext: AudioPortExt,
}

impl Aidl for AudioPort {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.id);
            p.write_str16(&self.name);
            write_vec(p, &self.profiles);
            write_obj(p, &self.flags);
            write_vec(p, &self.extra_audio_descriptors);
            write_vec(p, &self.gains);
            write_obj(p, &self.ext);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.id = p.read_i32()?;
            }
            if more(p) {
                v.name = p.read_str16()?;
            }
            if more(p) {
                v.profiles = read_vec(p)?;
            }
            if more(p) {
                v.flags = read_obj(p)?;
            }
            if more(p) {
                v.extra_audio_descriptors = read_vec(p)?;
            }
            if more(p) {
                v.gains = read_vec(p)?;
            }
            if more(p) {
                v.ext = read_obj(p)?;
            }
            Ok(v)
        })
    }
}

/// `Int { int value; }`, `Float`, `Boolean`: the boxed types of `@nullable` primitives.
macro_rules! boxed {
    ($name:ident, $t:ty, $w:ident, $r:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Default)]
        pub struct $name {
            pub value: $t,
        }
        impl Aidl for $name {
            fn write(&self, p: &mut Parcel) {
                write_parcelable(p, |p| p.$w(self.value))
            }
            fn read(p: &mut Parcel) -> PResult<Self> {
                read_parcelable(p, |p, more| {
                    let mut v = Self::default();
                    if more(p) {
                        v.value = p.$r()?;
                    }
                    Ok(v)
                })
            }
        }
    };
}
boxed!(Int, i32, write_i32, read_i32);
boxed!(Float, f32, write_f32, read_f32);
boxed!(Boolean, bool, write_bool, read_bool);

/// `AudioPortConfig { int id; int portId; @nullable Int sampleRate; @nullable AudioChannelLayout channelMask;
/// @nullable AudioFormatDescription format; @nullable AudioGainConfig gain; @nullable AudioIoFlags flags; AudioPortExt ext; }`
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AudioPortConfig {
    pub id: i32,
    pub port_id: i32,
    pub sample_rate: Option<Int>,
    pub channel_mask: Option<AudioChannelLayout>,
    pub format: Option<AudioFormatDescription>,
    pub gain: Option<AudioGainConfig>,
    pub flags: Option<AudioIoFlags>,
    pub ext: AudioPortExt,
}

impl Aidl for AudioPortConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.id);
            p.write_i32(self.port_id);
            write_opt(p, &self.sample_rate);
            write_opt(p, &self.channel_mask);
            write_opt(p, &self.format);
            write_opt(p, &self.gain);
            write_opt(p, &self.flags);
            write_obj(p, &self.ext);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.id = p.read_i32()?;
            }
            if more(p) {
                v.port_id = p.read_i32()?;
            }
            if more(p) {
                v.sample_rate = read_opt(p)?;
            }
            if more(p) {
                v.channel_mask = read_opt(p)?;
            }
            if more(p) {
                v.format = read_opt(p)?;
            }
            if more(p) {
                v.gain = read_opt(p)?;
            }
            if more(p) {
                v.flags = read_opt(p)?;
            }
            if more(p) {
                v.ext = read_obj(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioConfigBase { int sampleRate; AudioChannelLayout channelMask; AudioFormatDescription format; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioConfigBase {
    pub sample_rate: i32,
    pub channel_mask: AudioChannelLayout,
    pub format: AudioFormatDescription,
}

impl Aidl for AudioConfigBase {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.sample_rate);
            write_obj(p, &self.channel_mask);
            write_obj(p, &self.format);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.sample_rate = p.read_i32()?;
            }
            if more(p) {
                v.channel_mask = read_obj(p)?;
            }
            if more(p) {
                v.format = read_obj(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioOffloadInfo { AudioConfigBase base; AudioStreamType streamType = INVALID; int bitRatePerSecond; long durationUs;
/// boolean hasVideo; boolean isStreaming; int bitWidth = 16; int offloadBufferSize; AudioUsage usage = INVALID;
/// AudioEncapsulationMode encapsulationMode = INVALID; int contentId; int syncId; }`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioOffloadInfo {
    pub base: AudioConfigBase,
    pub stream_type: i32,
    pub bit_rate_per_second: i32,
    pub duration_us: i64,
    pub has_video: bool,
    pub is_streaming: bool,
    pub bit_width: i32,
    pub offload_buffer_size: i32,
    pub usage: i32,
    pub encapsulation_mode: i32,
    pub content_id: i32,
    pub sync_id: i32,
}

impl Default for AudioOffloadInfo {
    fn default() -> Self {
        AudioOffloadInfo {
            base: AudioConfigBase::default(),
            stream_type: audio_stream_type::INVALID,
            bit_rate_per_second: 0,
            duration_us: 0,
            has_video: false,
            is_streaming: false,
            bit_width: 16,
            offload_buffer_size: 0,
            usage: audio_usage::INVALID,
            encapsulation_mode: -1,
            content_id: 0,
            sync_id: 0,
        }
    }
}

impl Aidl for AudioOffloadInfo {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_obj(p, &self.base);
            p.write_i32(self.stream_type);
            p.write_i32(self.bit_rate_per_second);
            p.write_i64(self.duration_us);
            p.write_bool(self.has_video);
            p.write_bool(self.is_streaming);
            p.write_i32(self.bit_width);
            p.write_i32(self.offload_buffer_size);
            p.write_i32(self.usage);
            p.write_i32(self.encapsulation_mode);
            p.write_i32(self.content_id);
            p.write_i32(self.sync_id);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.base = read_obj(p)?;
            }
            if more(p) {
                v.stream_type = p.read_i32()?;
            }
            if more(p) {
                v.bit_rate_per_second = p.read_i32()?;
            }
            if more(p) {
                v.duration_us = p.read_i64()?;
            }
            if more(p) {
                v.has_video = p.read_bool()?;
            }
            if more(p) {
                v.is_streaming = p.read_bool()?;
            }
            if more(p) {
                v.bit_width = p.read_i32()?;
            }
            if more(p) {
                v.offload_buffer_size = p.read_i32()?;
            }
            if more(p) {
                v.usage = p.read_i32()?;
            }
            if more(p) {
                v.encapsulation_mode = p.read_i32()?;
            }
            if more(p) {
                v.content_id = p.read_i32()?;
            }
            if more(p) {
                v.sync_id = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `AudioMMapPolicyInfo { AudioDevice device; AudioMMapPolicy mmapPolicy = UNSPECIFIED; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioMMapPolicyInfo {
    pub device: AudioDevice,
    pub mmap_policy: i32,
}

impl Aidl for AudioMMapPolicyInfo {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_obj(p, &self.device);
            p.write_i32(self.mmap_policy);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.device = read_obj(p)?;
            }
            if more(p) {
                v.mmap_policy = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `MicrophoneInfo` (see MicrophoneInfo.aidl).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MicrophoneInfo {
    pub id: String,
    pub device: AudioDevice,
    pub location: i32,
    pub group: i32,
    pub index_in_the_group: i32,
    pub sensitivity: Option<MicSensitivity>,
    pub directionality: i32,
    pub frequency_response: Vec<MicFrequencyResponsePoint>,
    pub position: Option<MicCoordinate>,
    pub orientation: Option<MicCoordinate>,
}

impl MicrophoneInfo {
    pub const GROUP_UNKNOWN: i32 = -1;
    pub const INDEX_IN_THE_GROUP_UNKNOWN: i32 = -1;
    pub fn new(id: &str, device: AudioDevice) -> Self {
        MicrophoneInfo {
            id: id.to_string(),
            device,
            group: Self::GROUP_UNKNOWN,
            index_in_the_group: Self::INDEX_IN_THE_GROUP_UNKNOWN,
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct MicSensitivity {
    pub level_db_fs: f32,
    pub max_spl_db: f32,
    pub min_spl_db: f32,
}
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct MicFrequencyResponsePoint {
    pub frequency_hz: f32,
    pub level_db: f32,
}
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct MicCoordinate {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

macro_rules! floats3 {
    ($name:ident, $($f:ident),+) => {
        impl Aidl for $name {
            fn write(&self, p: &mut Parcel) {
                write_parcelable(p, |p| { $(p.write_f32(self.$f);)+ })
            }
            fn read(p: &mut Parcel) -> PResult<Self> {
                read_parcelable(p, |p, more| {
                    let mut v = Self::default();
                    $( if more(p) { v.$f = p.read_f32()?; } )+
                    Ok(v)
                })
            }
        }
    };
}
floats3!(MicSensitivity, level_db_fs, max_spl_db, min_spl_db);
floats3!(MicFrequencyResponsePoint, frequency_hz, level_db);
floats3!(MicCoordinate, x, y, z);

impl Aidl for MicrophoneInfo {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_str16(&self.id);
            write_obj(p, &self.device);
            p.write_i32(self.location);
            p.write_i32(self.group);
            p.write_i32(self.index_in_the_group);
            write_opt(p, &self.sensitivity);
            p.write_i32(self.directionality);
            write_vec(p, &self.frequency_response);
            write_opt(p, &self.position);
            write_opt(p, &self.orientation);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = MicrophoneInfo { group: Self::GROUP_UNKNOWN, index_in_the_group: Self::INDEX_IN_THE_GROUP_UNKNOWN, ..Default::default() };
            if more(p) {
                v.id = p.read_str16()?;
            }
            if more(p) {
                v.device = read_obj(p)?;
            }
            if more(p) {
                v.location = p.read_i32()?;
            }
            if more(p) {
                v.group = p.read_i32()?;
            }
            if more(p) {
                v.index_in_the_group = p.read_i32()?;
            }
            if more(p) {
                v.sensitivity = read_opt(p)?;
            }
            if more(p) {
                v.directionality = p.read_i32()?;
            }
            if more(p) {
                v.frequency_response = read_vec(p)?;
            }
            if more(p) {
                v.position = read_opt(p)?;
            }
            if more(p) {
                v.orientation = read_opt(p)?;
            }
            Ok(v)
        })
    }
}

/// `MicrophoneDynamicInfo { @utf8InCpp String id; ChannelMapping[] channelMapping; }` (`ChannelMapping`: UNUSED 0, DIRECT 1, PROCESSED 2).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MicrophoneDynamicInfo {
    pub id: String,
    pub channel_mapping: Vec<i32>,
}

impl Aidl for MicrophoneDynamicInfo {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_str16(&self.id);
            write_ints(p, &self.channel_mapping);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.id = p.read_str16()?;
            }
            if more(p) {
                v.channel_mapping = read_ints(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioPlaybackRate { float speed; float pitch; TimestretchMode timestretchMode = DEFAULT; TimestretchFallbackMode fallbackMode = SYS_RESERVED_DEFAULT; }`
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct AudioPlaybackRate {
    pub speed: f32,
    pub pitch: f32,
    pub timestretch_mode: i32,
    pub fallback_mode: i32,
}

impl Aidl for AudioPlaybackRate {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_f32(self.speed);
            p.write_f32(self.pitch);
            p.write_i32(self.timestretch_mode);
            p.write_i32(self.fallback_mode);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.speed = p.read_f32()?;
            }
            if more(p) {
                v.pitch = p.read_f32()?;
            }
            if more(p) {
                v.timestretch_mode = p.read_i32()?;
            }
            if more(p) {
                v.fallback_mode = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `AudioUuid { int timeLow; int timeMid; int timeHiAndVersion; int clockSeq; byte[] node; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioUuid {
    pub time_low: i32,
    pub time_mid: i32,
    pub time_hi_and_version: i32,
    pub clock_seq: i32,
    pub node: Vec<u8>,
}

impl Aidl for AudioUuid {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.time_low);
            p.write_i32(self.time_mid);
            p.write_i32(self.time_hi_and_version);
            p.write_i32(self.clock_seq);
            write_bytes(p, &self.node);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.time_low = p.read_i32()?;
            }
            if more(p) {
                v.time_mid = p.read_i32()?;
            }
            if more(p) {
                v.time_hi_and_version = p.read_i32()?;
            }
            if more(p) {
                v.clock_seq = p.read_i32()?;
            }
            if more(p) {
                v.node = read_bytes(p)?;
            }
            Ok(v)
        })
    }
}

// ---------------------------------------------------------------- engine configuration

/// `AudioAttributes { AudioContentType contentType = UNKNOWN; AudioUsage usage = UNKNOWN; AudioSource source = DEFAULT;
/// int flags = NONE(0); @utf8InCpp String[] tags; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioAttributes {
    pub content_type: i32,
    pub usage: i32,
    pub source: i32,
    pub flags: i32,
    pub tags: Vec<String>,
}

impl Aidl for AudioAttributes {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.content_type);
            p.write_i32(self.usage);
            p.write_i32(self.source);
            p.write_i32(self.flags);
            write_strs(p, &self.tags);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.content_type = p.read_i32()?;
            }
            if more(p) {
                v.usage = p.read_i32()?;
            }
            if more(p) {
                v.source = p.read_i32()?;
            }
            if more(p) {
                v.flags = p.read_i32()?;
            }
            if more(p) {
                v.tags = read_strs(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioHalAttributesGroup { AudioStreamType streamType = INVALID; @utf8InCpp String volumeGroupName; AudioAttributes[] attributes; }`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioHalAttributesGroup {
    pub stream_type: i32,
    pub volume_group_name: String,
    pub attributes: Vec<AudioAttributes>,
}

impl Default for AudioHalAttributesGroup {
    fn default() -> Self {
        AudioHalAttributesGroup { stream_type: audio_stream_type::INVALID, volume_group_name: String::new(), attributes: Vec::new() }
    }
}

impl Aidl for AudioHalAttributesGroup {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.stream_type);
            p.write_str16(&self.volume_group_name);
            write_vec(p, &self.attributes);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.stream_type = p.read_i32()?;
            }
            if more(p) {
                v.volume_group_name = p.read_str16()?;
            }
            if more(p) {
                v.attributes = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioHalProductStrategy { int id = SYS_RESERVED_NONE(-1); AudioHalAttributesGroup[] attributesGroups;
/// @nullable @utf8InCpp String name; int zoneId = DEFAULT(0); }`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioHalProductStrategy {
    pub id: i32,
    pub attributes_groups: Vec<AudioHalAttributesGroup>,
    pub name: Option<String>,
    pub zone_id: i32,
}

impl Default for AudioHalProductStrategy {
    fn default() -> Self {
        AudioHalProductStrategy { id: -1, attributes_groups: Vec::new(), name: None, zone_id: 0 }
    }
}

impl Aidl for AudioHalProductStrategy {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.id);
            write_vec(p, &self.attributes_groups);
            p.write_string16(self.name.as_deref());
            p.write_i32(self.zone_id);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.id = p.read_i32()?;
            }
            if more(p) {
                v.attributes_groups = read_vec(p)?;
            }
            if more(p) {
                v.name = p.read_string16()?;
            }
            if more(p) {
                v.zone_id = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `AudioHalVolumeCurve.CurvePoint { byte index; int attenuationMb; }`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CurvePoint {
    pub index: i8,
    pub attenuation_mb: i32,
}

impl Aidl for CurvePoint {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i8(self.index);
            p.write_i32(self.attenuation_mb);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.index = p.read_i8()?;
            }
            if more(p) {
                v.attenuation_mb = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `AudioHalVolumeCurve { DeviceCategory deviceCategory = SPEAKER(1); CurvePoint[] curvePoints; }` (`DeviceCategory` is a byte enum:
/// HEADSET 0, SPEAKER 1, EARPIECE 2, EXT_MEDIA 3, HEARING_AID 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioHalVolumeCurve {
    pub device_category: i8,
    pub curve_points: Vec<CurvePoint>,
}

impl Default for AudioHalVolumeCurve {
    fn default() -> Self {
        AudioHalVolumeCurve { device_category: 1, curve_points: Vec::new() }
    }
}

impl Aidl for AudioHalVolumeCurve {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i8(self.device_category);
            write_vec(p, &self.curve_points);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.device_category = p.read_i8()?;
            }
            if more(p) {
                v.curve_points = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioHalVolumeGroup { @utf8InCpp String name; int minIndex; int maxIndex; AudioHalVolumeCurve[] volumeCurves; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioHalVolumeGroup {
    pub name: String,
    pub min_index: i32,
    pub max_index: i32,
    pub volume_curves: Vec<AudioHalVolumeCurve>,
}

impl Aidl for AudioHalVolumeGroup {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_str16(&self.name);
            p.write_i32(self.min_index);
            p.write_i32(self.max_index);
            write_vec(p, &self.volume_curves);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.name = p.read_str16()?;
            }
            if more(p) {
                v.min_index = p.read_i32()?;
            }
            if more(p) {
                v.max_index = p.read_i32()?;
            }
            if more(p) {
                v.volume_curves = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioHalEngineConfig { int defaultProductStrategyId = SYS_RESERVED_NONE(-1); AudioHalProductStrategy[] productStrategies;
/// AudioHalVolumeGroup[] volumeGroups; @nullable CapSpecificConfig capSpecificConfig; }`. The CAP (configurable audio policy)
/// config is not supported: it is always `null`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioHalEngineConfig {
    pub default_product_strategy_id: i32,
    pub product_strategies: Vec<AudioHalProductStrategy>,
    pub volume_groups: Vec<AudioHalVolumeGroup>,
}

impl Default for AudioHalEngineConfig {
    fn default() -> Self {
        AudioHalEngineConfig { default_product_strategy_id: -1, product_strategies: Vec::new(), volume_groups: Vec::new() }
    }
}

impl Aidl for AudioHalEngineConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.default_product_strategy_id);
            write_vec(p, &self.product_strategies);
            write_vec(p, &self.volume_groups);
            p.write_i32(0); // capSpecificConfig: null
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.default_product_strategy_id = p.read_i32()?;
            }
            if more(p) {
                v.product_strategies = read_vec(p)?;
            }
            if more(p) {
                v.volume_groups = read_vec(p)?;
            }
            // a capSpecificConfig, if present, is skipped with the parcelable
            Ok(v)
        })
    }
}

// ====================================================================== android.hardware.audio.common

/// `PlaybackTrackMetadata { AudioUsage usage = INVALID; AudioContentType contentType = UNKNOWN; float gain;
/// AudioChannelLayout channelMask; @nullable AudioDevice sourceDevice; @utf8InCpp String[] tags; }`
#[derive(Clone, Debug, PartialEq)]
pub struct PlaybackTrackMetadata {
    pub usage: i32,
    pub content_type: i32,
    pub gain: f32,
    pub channel_mask: AudioChannelLayout,
    pub source_device: Option<AudioDevice>,
    pub tags: Vec<String>,
}

impl Default for PlaybackTrackMetadata {
    fn default() -> Self {
        PlaybackTrackMetadata {
            usage: audio_usage::INVALID,
            content_type: audio_content_type::UNKNOWN,
            gain: 0.0,
            channel_mask: AudioChannelLayout::default(),
            source_device: None,
            tags: Vec::new(),
        }
    }
}

impl Aidl for PlaybackTrackMetadata {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.usage);
            p.write_i32(self.content_type);
            p.write_f32(self.gain);
            write_obj(p, &self.channel_mask);
            write_opt(p, &self.source_device);
            write_strs(p, &self.tags);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.usage = p.read_i32()?;
            }
            if more(p) {
                v.content_type = p.read_i32()?;
            }
            if more(p) {
                v.gain = p.read_f32()?;
            }
            if more(p) {
                v.channel_mask = read_obj(p)?;
            }
            if more(p) {
                v.source_device = read_opt(p)?;
            }
            if more(p) {
                v.tags = read_strs(p)?;
            }
            Ok(v)
        })
    }
}

/// `RecordTrackMetadata { AudioSource source = SYS_RESERVED_INVALID; float gain; @nullable AudioDevice destinationDevice;
/// AudioChannelLayout channelMask; @utf8InCpp String[] tags; }`
#[derive(Clone, Debug, PartialEq)]
pub struct RecordTrackMetadata {
    pub source: i32,
    pub gain: f32,
    pub destination_device: Option<AudioDevice>,
    pub channel_mask: AudioChannelLayout,
    pub tags: Vec<String>,
}

impl Default for RecordTrackMetadata {
    fn default() -> Self {
        RecordTrackMetadata {
            source: audio_source::SYS_RESERVED_INVALID,
            gain: 0.0,
            destination_device: None,
            channel_mask: AudioChannelLayout::default(),
            tags: Vec::new(),
        }
    }
}

impl Aidl for RecordTrackMetadata {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.source);
            p.write_f32(self.gain);
            write_opt(p, &self.destination_device);
            write_obj(p, &self.channel_mask);
            write_strs(p, &self.tags);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.source = p.read_i32()?;
            }
            if more(p) {
                v.gain = p.read_f32()?;
            }
            if more(p) {
                v.destination_device = read_opt(p)?;
            }
            if more(p) {
                v.channel_mask = read_obj(p)?;
            }
            if more(p) {
                v.tags = read_strs(p)?;
            }
            Ok(v)
        })
    }
}

/// `SourceMetadata { PlaybackTrackMetadata[] tracks; }`
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SourceMetadata {
    pub tracks: Vec<PlaybackTrackMetadata>,
}

impl Aidl for SourceMetadata {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| write_vec(p, &self.tracks))
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.tracks = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

/// `SinkMetadata { RecordTrackMetadata[] tracks; }`
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SinkMetadata {
    pub tracks: Vec<RecordTrackMetadata>,
}

impl Aidl for SinkMetadata {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| write_vec(p, &self.tracks))
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.tracks = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioOffloadMetadata { int sampleRate; AudioChannelLayout channelMask; int averageBitRatePerSecond; int delayFrames; int paddingFrames; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioOffloadMetadata {
    pub sample_rate: i32,
    pub channel_mask: AudioChannelLayout,
    pub average_bit_rate_per_second: i32,
    pub delay_frames: i32,
    pub padding_frames: i32,
}

impl Aidl for AudioOffloadMetadata {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.sample_rate);
            write_obj(p, &self.channel_mask);
            p.write_i32(self.average_bit_rate_per_second);
            p.write_i32(self.delay_frames);
            p.write_i32(self.padding_frames);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.sample_rate = p.read_i32()?;
            }
            if more(p) {
                v.channel_mask = read_obj(p)?;
            }
            if more(p) {
                v.average_bit_rate_per_second = p.read_i32()?;
            }
            if more(p) {
                v.delay_frames = p.read_i32()?;
            }
            if more(p) {
                v.padding_frames = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

// ====================================================================== android.hardware.audio.core

/// `AudioPatch { int id; int[] sourcePortConfigIds; int[] sinkPortConfigIds; int minimumStreamBufferSizeFrames; int[] latenciesMs; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioPatch {
    pub id: i32,
    pub source_port_config_ids: Vec<i32>,
    pub sink_port_config_ids: Vec<i32>,
    pub minimum_stream_buffer_size_frames: i32,
    pub latencies_ms: Vec<i32>,
}

impl Aidl for AudioPatch {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.id);
            write_ints(p, &self.source_port_config_ids);
            write_ints(p, &self.sink_port_config_ids);
            p.write_i32(self.minimum_stream_buffer_size_frames);
            write_ints(p, &self.latencies_ms);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.id = p.read_i32()?;
            }
            if more(p) {
                v.source_port_config_ids = read_ints(p)?;
            }
            if more(p) {
                v.sink_port_config_ids = read_ints(p)?;
            }
            if more(p) {
                v.minimum_stream_buffer_size_frames = p.read_i32()?;
            }
            if more(p) {
                v.latencies_ms = read_ints(p)?;
            }
            Ok(v)
        })
    }
}

/// `AudioRoute { int[] sourcePortIds; int sinkPortId; boolean isExclusive; }`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AudioRoute {
    pub source_port_ids: Vec<i32>,
    pub sink_port_id: i32,
    pub is_exclusive: bool,
}

impl Aidl for AudioRoute {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_ints(p, &self.source_port_ids);
            p.write_i32(self.sink_port_id);
            p.write_bool(self.is_exclusive);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.source_port_ids = read_ints(p)?;
            }
            if more(p) {
                v.sink_port_id = p.read_i32()?;
            }
            if more(p) {
                v.is_exclusive = p.read_bool()?;
            }
            Ok(v)
        })
    }
}

/// `ModuleDebug { boolean simulateDeviceConnections; int streamTransientStateDelayMs; }`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ModuleDebug {
    pub simulate_device_connections: bool,
    pub stream_transient_state_delay_ms: i32,
}

impl Aidl for ModuleDebug {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_bool(self.simulate_device_connections);
            p.write_i32(self.stream_transient_state_delay_ms);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.simulate_device_connections = p.read_bool()?;
            }
            if more(p) {
                v.stream_transient_state_delay_ms = p.read_i32()?;
            }
            Ok(v)
        })
    }
}

/// `VendorParameter { @utf8InCpp String id; ParcelableHolder ext; }`. The holder's payload is kept as opaque bytes
/// (stability + length + data, `ParcelableHolder::writeToParcel`); we never produce one with content.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct VendorParameter {
    pub id: String,
    pub ext_stability: i32,
    pub ext_data: Vec<u8>,
}

impl Aidl for VendorParameter {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_str16(&self.id);
            // ParcelableHolder: int32 stability, int32 size, the payload (a String16 type name then the parcelable)
            p.write_i32(self.ext_stability);
            p.write_i32(self.ext_data.len() as i32);
            p.write_bytes_padded(&self.ext_data);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.id = p.read_str16()?;
            }
            if more(p) {
                v.ext_stability = p.read_i32()?;
                let n = p.read_i32()?;
                if n < 0 {
                    return Err(BAD_VALUE);
                }
                let start = p.data_position();
                let end = start.checked_add(n as usize).ok_or(BAD_VALUE)?;
                if end > p.data_size() {
                    return Err(BAD_VALUE);
                }
                v.ext_data = p.data()[start..end].to_vec();
                p.set_data_position(end)?;
            }
            Ok(v)
        })
    }
}

/// `SurroundSoundConfig { SurroundFormatFamily[] formatFamilies; }` with
/// `SurroundFormatFamily { AudioFormatDescription primaryFormat; AudioFormatDescription[] subFormats; }`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SurroundSoundConfig {
    pub format_families: Vec<SurroundFormatFamily>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SurroundFormatFamily {
    pub primary_format: AudioFormatDescription,
    pub sub_formats: Vec<AudioFormatDescription>,
}

impl Aidl for SurroundFormatFamily {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_obj(p, &self.primary_format);
            write_vec(p, &self.sub_formats);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.primary_format = read_obj(p)?;
            }
            if more(p) {
                v.sub_formats = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

impl Aidl for SurroundSoundConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| write_vec(p, &self.format_families))
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.format_families = read_vec(p)?;
            }
            Ok(v)
        })
    }
}

/// `IModule.OpenInputStreamArguments { int portConfigId; SinkMetadata sinkMetadata; long bufferSizeFrames; }`
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OpenInputStreamArguments {
    pub port_config_id: i32,
    pub sink_metadata: SinkMetadata,
    pub buffer_size_frames: i64,
}

impl Aidl for OpenInputStreamArguments {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            p.write_i32(self.port_config_id);
            write_obj(p, &self.sink_metadata);
            p.write_i64(self.buffer_size_frames);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.port_config_id = p.read_i32()?;
            }
            if more(p) {
                v.sink_metadata = read_obj(p)?;
            }
            if more(p) {
                v.buffer_size_frames = p.read_i64()?;
            }
            Ok(v)
        })
    }
}

/// `IModule.OpenOutputStreamArguments { int portConfigId; SourceMetadata sourceMetadata; @nullable AudioOffloadInfo offloadInfo;
/// long bufferSizeFrames; @nullable IStreamCallback callback; @nullable IStreamOutEventCallback eventCallback; }`.
/// The two callbacks are binder objects: they are read separately, see `service`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OpenOutputStreamArguments {
    pub port_config_id: i32,
    pub source_metadata: SourceMetadata,
    pub offload_info: Option<AudioOffloadInfo>,
    pub buffer_size_frames: i64,
}

/// `MmapBufferDescriptor { Ashmem sharedMemory; long burstSizeFrames; int flags; }` (`Ashmem { ParcelFileDescriptor fd; long size; }`).
#[derive(Debug)]
pub struct MmapBufferDescriptor {
    pub fd: OwnedFd,
    pub size: i64,
    pub burst_size_frames: i64,
    pub flags: i32,
}

impl MmapBufferDescriptor {
    pub fn write(&self, p: &mut Parcel) -> PResult<()> {
        let start = p.begin_parcelable();
        // sharedMemory: Ashmem (marker, size, fd (non-null PFD), size)
        p.write_i32(1);
        let a = p.begin_parcelable();
        p.write_i32(1);
        p.write_i32(0);
        {
            use std::os::fd::AsFd;
            p.write_file_descriptor(self.fd.as_fd())?;
        }
        p.write_i64(self.size);
        p.end_parcelable(a);
        p.write_i64(self.burst_size_frames);
        p.write_i32(self.flags);
        p.end_parcelable(start);
        Ok(())
    }

    pub fn read(p: &mut Parcel) -> PResult<MmapBufferDescriptor> {
        let end = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        let aend = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        let comm = p.read_i32()?;
        let fd = p.read_file_descriptor()?;
        if comm != 0 {
            let _ = p.read_file_descriptor()?;
        }
        let size = p.read_i64()?;
        p.skip_to(aend)?;
        let burst_size_frames = p.read_i64()?;
        let flags = p.read_i32()?;
        p.skip_to(end)?;
        Ok(MmapBufferDescriptor { fd, size, burst_size_frames, flags })
    }
}

/// `IModule.SupportedPlaybackRateFactors { float minSpeed; float maxSpeed; float minPitch; float maxPitch; }`
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct SupportedPlaybackRateFactors {
    pub min_speed: f32,
    pub max_speed: f32,
    pub min_pitch: f32,
    pub max_pitch: f32,
}
floats3!(SupportedPlaybackRateFactors, min_speed, max_speed, min_pitch, max_pitch);

/// `IModule.ScreenRotation` (`DEG_0 = 0 ... DEG_270 = 3`).
pub mod screen_rotation {
    pub const DEG_0: i32 = 0;
    pub const DEG_90: i32 = 1;
    pub const DEG_180: i32 = 2;
    pub const DEG_270: i32 = 3;
}

/// `ITelephony.TelecomConfig { @nullable Float voiceVolume; TtyMode ttyMode = UNSPECIFIED(-1); @nullable Boolean isHacEnabled; }`
#[derive(Clone, Debug, PartialEq)]
pub struct TelecomConfig {
    pub voice_volume: Option<Float>,
    pub tty_mode: i32,
    pub is_hac_enabled: Option<Boolean>,
}

impl Default for TelecomConfig {
    fn default() -> Self {
        TelecomConfig { voice_volume: None, tty_mode: -1, is_hac_enabled: None }
    }
}

impl Aidl for TelecomConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_opt(p, &self.voice_volume);
            p.write_i32(self.tty_mode);
            write_opt(p, &self.is_hac_enabled);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.voice_volume = read_opt(p)?;
            }
            if more(p) {
                v.tty_mode = p.read_i32()?;
            }
            if more(p) {
                v.is_hac_enabled = read_opt(p)?;
            }
            Ok(v)
        })
    }
}

/// `IBluetooth.ScoConfig { @nullable Boolean isEnabled; @nullable Boolean isNrecEnabled; Mode mode = UNSPECIFIED; @nullable String debugName; }`
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScoConfig {
    pub is_enabled: Option<Boolean>,
    pub is_nrec_enabled: Option<Boolean>,
    pub mode: i32,
    pub debug_name: Option<String>,
}

impl Aidl for ScoConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_opt(p, &self.is_enabled);
            write_opt(p, &self.is_nrec_enabled);
            p.write_i32(self.mode);
            p.write_string16(self.debug_name.as_deref());
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.is_enabled = read_opt(p)?;
            }
            if more(p) {
                v.is_nrec_enabled = read_opt(p)?;
            }
            if more(p) {
                v.mode = p.read_i32()?;
            }
            if more(p) {
                v.debug_name = p.read_string16()?;
            }
            Ok(v)
        })
    }
}

/// `IBluetooth.HfpConfig { @nullable Boolean isEnabled; @nullable Int sampleRate; @nullable Float volume; }`
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HfpConfig {
    pub is_enabled: Option<Boolean>,
    pub sample_rate: Option<Int>,
    pub volume: Option<Float>,
}

impl Aidl for HfpConfig {
    fn write(&self, p: &mut Parcel) {
        write_parcelable(p, |p| {
            write_opt(p, &self.is_enabled);
            write_opt(p, &self.sample_rate);
            write_opt(p, &self.volume);
        })
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        read_parcelable(p, |p, more| {
            let mut v = Self::default();
            if more(p) {
                v.is_enabled = read_opt(p)?;
            }
            if more(p) {
                v.sample_rate = read_opt(p)?;
            }
            if more(p) {
                v.volume = read_opt(p)?;
            }
            Ok(v)
        })
    }
}

// ====================================================================== the stream descriptor's FMQ payloads

/// `StreamDescriptor.State`.
pub mod stream_state {
    pub const STANDBY: i32 = 1;
    pub const IDLE: i32 = 2;
    pub const ACTIVE: i32 = 3;
    pub const PAUSED: i32 = 4;
    pub const DRAINING: i32 = 5;
    pub const DRAIN_PAUSED: i32 = 6;
    pub const TRANSFERRING: i32 = 7;
    pub const TRANSFER_PAUSED: i32 = 8;
    pub const ERROR: i32 = 100;
    /// Not a wire value: the state of a stream that was closed.
    pub const CLOSED: i32 = -1;
}

/// `StreamDescriptor.DrainMode` (a byte enum).
pub mod drain_mode {
    pub const DRAIN_UNSPECIFIED: i8 = 0;
    pub const DRAIN_ALL: i8 = 1;
    pub const DRAIN_EARLY_NOTIFY: i8 = 2;
}

/// `StreamDescriptor.Command` (`@FixedSize union`), the payload of the command FMQ.
///
/// Memory layout (a C++ object, not a parcel): the AIDL compiler lays a fixed-size union out as
/// `{ Tag _tag (uint8_t); union _value (each member aligned to its own alignment) }` with the union
/// aligned to the largest member alignment; here the largest member is `int` (4), so `sizeof == 8`:
/// byte 0 = tag, bytes 1..4 padding, bytes 4..8 the value (`int`, or a `byte` DrainMode in byte 4, `Void` has no content).
/// (`aidl_to_cpp_common.cpp`: `SizeOfDefinedType`, `UnionWriter::PrivateFields`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    HalReservedExit(i32),
    GetStatus,
    Start,
    Burst(i32),
    Drain(i8),
    Standby,
    Pause,
    Flush,
}

impl Command {
    /// `sizeof(StreamDescriptor::Command)`.
    pub const SIZE: usize = 8;

    pub fn tag(&self) -> u8 {
        match self {
            Command::HalReservedExit(_) => 0,
            Command::GetStatus => 1,
            Command::Start => 2,
            Command::Burst(_) => 3,
            Command::Drain(_) => 4,
            Command::Standby => 5,
            Command::Pause => 6,
            Command::Flush => 7,
        }
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0] = self.tag();
        match *self {
            Command::HalReservedExit(v) | Command::Burst(v) => b[4..8].copy_from_slice(&v.to_le_bytes()),
            Command::Drain(m) => b[4] = m as u8,
            _ => {}
        }
        b
    }

    /// Reads a command from FMQ memory. `None` for a tag this version does not know.
    pub fn from_bytes(b: &[u8]) -> Option<Command> {
        if b.len() < Self::SIZE {
            return None;
        }
        let v = i32::from_le_bytes(b[4..8].try_into().unwrap());
        Some(match b[0] {
            0 => Command::HalReservedExit(v),
            1 => Command::GetStatus,
            2 => Command::Start,
            3 => Command::Burst(v),
            4 => Command::Drain(b[4] as i8),
            5 => Command::Standby,
            6 => Command::Pause,
            7 => Command::Flush,
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Command::HalReservedExit(_) => "halReservedExit",
            Command::GetStatus => "getStatus",
            Command::Start => "start",
            Command::Burst(_) => "burst",
            Command::Drain(_) => "drain",
            Command::Standby => "standby",
            Command::Pause => "pause",
            Command::Flush => "flush",
        }
    }
}

/// `StreamDescriptor.Position { long frames = UNKNOWN(-1); long timeNs = UNKNOWN(-1); }` (`@FixedSize`: two int64).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub frames: i64,
    pub time_ns: i64,
}

impl Position {
    pub const UNKNOWN: i64 = -1;
    pub const UNKNOWN_POSITION: Position = Position { frames: -1, time_ns: -1 };
}

impl Default for Position {
    fn default() -> Self {
        Position::UNKNOWN_POSITION
    }
}

/// `StreamDescriptor.Reply` (`@FixedSize` parcelable), the payload of the reply FMQ. C struct layout
/// (natural alignment, in field order): `int status @0; int fmqByteCount @4; Position observable @8; Position hardware @24;
/// int latencyMs @40; int xrunFrames @44; State state @48;` and the struct is padded to its alignment (8): `sizeof == 56`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: i32,
    pub fmq_byte_count: i32,
    pub observable: Position,
    pub hardware: Position,
    pub latency_ms: i32,
    pub xrun_frames: i32,
    pub state: i32,
}

impl Reply {
    /// `sizeof(StreamDescriptor::Reply)`.
    pub const SIZE: usize = 56;
    pub const LATENCY_UNKNOWN: i32 = -1;

    /// A zeroed reply, like `StreamDescriptor::Reply{}` (default member initializers: positions UNKNOWN, state STANDBY).
    pub fn new() -> Reply {
        Reply {
            status: 0,
            fmq_byte_count: 0,
            observable: Position::UNKNOWN_POSITION,
            hardware: Position::UNKNOWN_POSITION,
            latency_ms: 0,
            xrun_frames: 0,
            state: stream_state::STANDBY,
        }
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..4].copy_from_slice(&self.status.to_le_bytes());
        b[4..8].copy_from_slice(&self.fmq_byte_count.to_le_bytes());
        b[8..16].copy_from_slice(&self.observable.frames.to_le_bytes());
        b[16..24].copy_from_slice(&self.observable.time_ns.to_le_bytes());
        b[24..32].copy_from_slice(&self.hardware.frames.to_le_bytes());
        b[32..40].copy_from_slice(&self.hardware.time_ns.to_le_bytes());
        b[40..44].copy_from_slice(&self.latency_ms.to_le_bytes());
        b[44..48].copy_from_slice(&self.xrun_frames.to_le_bytes());
        b[48..52].copy_from_slice(&self.state.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Reply> {
        if b.len() < Self::SIZE {
            return None;
        }
        let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let i64_at = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        Some(Reply {
            status: i32_at(0),
            fmq_byte_count: i32_at(4),
            observable: Position { frames: i64_at(8), time_ns: i64_at(16) },
            hardware: Position { frames: i64_at(24), time_ns: i64_at(32) },
            latency_ms: i32_at(40),
            xrun_frames: i32_at(44),
            state: i32_at(48),
        })
    }
}

impl Default for Reply {
    fn default() -> Self {
        Reply::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T: Aidl + PartialEq + std::fmt::Debug>(v: T) {
        let mut p = Parcel::new();
        write_obj(&mut p, &v);
        p.rewind();
        let back: T = read_obj(&mut p).unwrap();
        assert_eq!(back, v);
        assert_eq!(p.data_avail(), 0, "all bytes consumed");
    }

    fn speaker_port() -> AudioPort {
        AudioPort {
            id: 2,
            name: "Speaker".into(),
            profiles: vec![AudioProfile {
                name: "".into(),
                format: AudioFormatDescription::pcm(pcm_type::INT_16_BIT),
                channel_masks: vec![AudioChannelLayout::mono(), AudioChannelLayout::stereo()],
                sample_rates: vec![44100, 48000],
                encapsulation_type: 0,
            }],
            flags: AudioIoFlags::Output(bit_mask(&[output_flags::PRIMARY])),
            extra_audio_descriptors: vec![],
            gains: vec![],
            ext: AudioPortExt::Device(AudioPortDeviceExt {
                device: AudioDevice {
                    type_: AudioDeviceDescription { type_: audio_device_type::OUT_SPEAKER, connection: String::new() },
                    address: AudioDeviceAddress::Id("bottom".into()),
                },
                flags: 1,
                ..Default::default()
            }),
        }
    }

    #[test]
    fn roundtrips() {
        roundtrip(AudioFormatDescription::pcm(pcm_type::FLOAT_32_BIT));
        roundtrip(AudioFormatDescription::encoded("audio/mpeg"));
        for c in [AudioChannelLayout::None(0), AudioChannelLayout::Invalid(0), AudioChannelLayout::IndexMask(3), AudioChannelLayout::stereo(), AudioChannelLayout::VoiceMask(0x4000)] {
            roundtrip(c);
        }
        roundtrip(speaker_port());
        roundtrip(AudioPortConfig {
            id: 5,
            port_id: 2,
            sample_rate: Some(Int { value: 48000 }),
            channel_mask: Some(AudioChannelLayout::stereo()),
            format: Some(AudioFormatDescription::pcm(pcm_type::INT_16_BIT)),
            gain: Some(AudioGainConfig { index: 0, mode: 1, channel_mask: AudioChannelLayout::stereo(), values: vec![-100], ramp_duration_ms: 0 }),
            flags: Some(AudioIoFlags::Input(8)),
            ext: AudioPortExt::Mix(AudioPortMixExt { handle: 7, usecase: AudioPortMixExtUseCase::Stream(3), max_open_stream_count: 1, max_active_stream_count: 1, recommended_mute_duration_ms: 0 }),
        });
        roundtrip(AudioPortConfig::default());
        roundtrip(AudioPatch { id: 3, source_port_config_ids: vec![1, 2], sink_port_config_ids: vec![9], minimum_stream_buffer_size_frames: 256, latencies_ms: vec![5] });
        roundtrip(AudioRoute { source_port_ids: vec![1, 2, 3], sink_port_id: 4, is_exclusive: true });
        roundtrip(SourceMetadata { tracks: vec![PlaybackTrackMetadata { usage: 1, gain: 0.5, tags: vec!["VX_a".into()], source_device: Some(AudioDevice::default()), ..Default::default() }] });
        roundtrip(SinkMetadata { tracks: vec![RecordTrackMetadata { source: 1, ..Default::default() }] });
        roundtrip(OpenInputStreamArguments { port_config_id: 9, sink_metadata: SinkMetadata::default(), buffer_size_frames: 960 });
        roundtrip(AudioOffloadInfo::default());
        roundtrip(MicrophoneInfo::new("Built-In Mic", AudioDevice::default()));
        roundtrip(AudioHalEngineConfig {
            default_product_strategy_id: 4,
            product_strategies: vec![AudioHalProductStrategy {
                id: 4,
                attributes_groups: vec![AudioHalAttributesGroup { stream_type: 3, volume_group_name: "AUDIO_STREAM_MUSIC".into(), attributes: vec![AudioAttributes::default()] }],
                name: Some("music".into()),
                zone_id: 0,
            }],
            volume_groups: vec![AudioHalVolumeGroup {
                name: "AUDIO_STREAM_MUSIC".into(),
                min_index: -1,
                max_index: -1,
                volume_curves: vec![AudioHalVolumeCurve { device_category: 1, curve_points: vec![CurvePoint { index: 1, attenuation_mb: -5800 }] }],
            }],
        });
        roundtrip(SurroundSoundConfig {
            format_families: vec![SurroundFormatFamily { primary_format: AudioFormatDescription::encoded("audio/ac3"), sub_formats: vec![] }],
        });
        roundtrip(VendorParameter { id: "x".into(), ext_stability: 1, ext_data: vec![1, 2, 3, 4] });
        roundtrip(TelecomConfig { voice_volume: Some(Float { value: 0.5 }), tty_mode: 0, is_hac_enabled: None });
        roundtrip(ScoConfig { is_enabled: Some(Boolean { value: true }), debug_name: Some("x".into()), ..Default::default() });
        roundtrip(HfpConfig::default());
        roundtrip(AudioUuid { time_low: 1, time_mid: 2, time_hi_and_version: 3, clock_seq: 4, node: vec![1, 2, 3, 4, 5, 6] });
        roundtrip(AudioMMapPolicyInfo { device: AudioDevice::default(), mmap_policy: audio_mmap_policy::AUTO });
        roundtrip(AudioPlaybackRate { speed: 1.0, pitch: 1.0, timestretch_mode: 0, fallback_mode: 0 });
    }

    /// Golden bytes: `AudioFormatDescription` written by the generated NDK code for 16 bit PCM
    /// (marker 1, size 16 = size + type + pcm + String16("")). byte enums are int32 on the wire.
    #[test]
    fn golden_audio_format_description() {
        let mut p = Parcel::new();
        write_obj(&mut p, &AudioFormatDescription::pcm(pcm_type::INT_16_BIT));
        assert_eq!(
            p.data(),
            &[
                1, 0, 0, 0, // non-null
                20, 0, 0, 0, // size: size word + type + pcm + (len + 2 bytes NUL padded to 4)
                1, 0, 0, 0, // type = PCM
                1, 0, 0, 0, // pcm = INT_16_BIT
                0, 0, 0, 0, 0, 0, 0, 0, // "" : length 0, NUL + pad
            ]
        );
    }

    #[test]
    fn golden_union_has_a_tag_and_no_size() {
        let mut p = Parcel::new();
        write_obj(&mut p, &AudioChannelLayout::stereo());
        assert_eq!(p.data(), &[1, 0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0]);
        let mut p = Parcel::new();
        write_obj(&mut p, &AudioIoFlags::Output(2));
        assert_eq!(p.data(), &[1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
    }

    #[test]
    fn command_and_reply_memory_layout() {
        // sizeof(Command) = 8: tag byte, 3 padding, 4 value
        assert_eq!(Command::Burst(0x01020304).to_bytes(), [3, 0, 0, 0, 4, 3, 2, 1]);
        assert_eq!(Command::Start.to_bytes(), [2, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(Command::Drain(drain_mode::DRAIN_EARLY_NOTIFY).to_bytes(), [4, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(Command::from_bytes(&[3, 0xEE, 0xEE, 0xEE, 16, 0, 0, 0]), Some(Command::Burst(16)), "padding bytes are ignored");
        assert_eq!(Command::from_bytes(&[4, 9, 9, 9, 1, 7, 7, 7]), Some(Command::Drain(1)));
        assert_eq!(Command::from_bytes(&[9, 0, 0, 0, 0, 0, 0, 0]), None);
        for c in [Command::HalReservedExit(-7), Command::GetStatus, Command::Start, Command::Burst(960), Command::Drain(2), Command::Standby, Command::Pause, Command::Flush] {
            assert_eq!(Command::from_bytes(&c.to_bytes()), Some(c));
        }
        let r = Reply {
            status: -22,
            fmq_byte_count: 3840,
            observable: Position { frames: 48000, time_ns: 123456789 },
            hardware: Position { frames: -1, time_ns: -1 },
            latency_ms: 20,
            xrun_frames: 5,
            state: stream_state::ACTIVE,
        };
        let b = r.to_bytes();
        assert_eq!(b.len(), 56);
        assert_eq!(&b[0..8], &[0xea, 0xff, 0xff, 0xff, 0x00, 0x0f, 0, 0]);
        assert_eq!(i64::from_le_bytes(b[8..16].try_into().unwrap()), 48000);
        assert_eq!(i64::from_le_bytes(b[24..32].try_into().unwrap()), -1);
        assert_eq!(i32::from_le_bytes(b[48..52].try_into().unwrap()), 3);
        assert_eq!(&b[52..56], &[0, 0, 0, 0], "tail padding");
        assert_eq!(Reply::from_bytes(&b), Some(r));
    }
}
