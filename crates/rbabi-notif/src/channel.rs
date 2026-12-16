//! `android.app.NotificationChannel` and `NotificationChannelGroup`.
//!
//! `NotificationChannel.writeToParcel` / `NotificationChannel(Parcel)` (core/java/android/app/NotificationChannel.java:359,
//! `writeToParcel` right after): every optional field is a `byte` flag (a whole int) followed by the value:
//!
//! ```text
//!   byte hasId [String16] byte hasName [String16] byte hasDesc [String16]
//!   int importance   byte bypassDnd   int lockscreenVisibility   byte hasSound [Uri]   byte lights
//!   int userLockedFields   byte userVisibleTaskShown   byte vibrationEnabled   byte showBadge   byte deleted
//!   byte hasGroup [String16]   int hasAudioAttributes(>0) [AudioAttributes]   int lightColor
//!   boolean blockableSystem   int allowBubbles   int originalImportance   String16 parentId   String16 conversationId
//!   boolean demoted   boolean importantConversation   long deletedTime   boolean importanceLockedDefaultApp
//!   long[] vibrationPattern     int hasVibrationEffect [VibrationEffect]      <- only with notification_channel_vibration_effect_api
//! ```
//!
//! Flag `android.app.notification_channel_vibration_effect_api` is **true** in the image
//! (`tools/android/aconfig.py get android/rootfs android.app.notification_channel_vibration_effect_api`), so the trailing
//! effect is written and read. The `VibrationEffect` is carried as raw bytes (see [`crate::media`]).
//!
//! `NotificationChannelGroup` (NotificationChannelGroup.java): `byte hasId [String16]`, `byte hasName [String16]`,
//! `byte hasDesc [String16]`, `byte hasChannels [writeParcelable(ParceledListSlice<NotificationChannel>)]` (class name
//! String16, then the slice), `boolean blocked`, `int userLockedFields`.

use rbabi_intent::{ParceledListSlice, Uri};
use rbbinder::{Parcel, Parcelable};

use crate::media::{AudioAttributes, skip_vibration_effect};
use crate::region::{Region, capture_with};
use crate::util::*;

pub const CHANNEL_CLASS: &str = "android.app.NotificationChannel";
pub const GROUP_CLASS: &str = "android.app.NotificationChannelGroup";
pub const PARCELED_LIST_SLICE_CLASS: &str = "android.content.pm.ParceledListSlice";

fn read_flagged_string(p: &mut Parcel) -> AbiResult<Option<String>> {
    if read_byte_flag(p)? != 0 { Ok(p.read_string16()?) } else { Ok(None) }
}
fn write_flagged_string(p: &mut Parcel, s: Option<&str>) {
    match s {
        Some(s) => {
            p.write_i32(1);
            p.write_string16(Some(s));
        }
        None => p.write_i32(0),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NotificationChannel {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub importance: i32,
    pub bypass_dnd: bool,
    pub lockscreen_visibility: i32,
    pub sound: Option<Uri>,
    pub lights: bool,
    pub user_locked_fields: i32,
    pub user_visible_task_shown: bool,
    pub vibration_enabled: bool,
    pub show_badge: bool,
    pub deleted: bool,
    pub group: Option<String>,
    pub audio_attributes: Option<AudioAttributes>,
    pub light_color: i32,
    pub blockable_system: bool,
    pub allow_bubbles: i32,
    pub original_importance: i32,
    pub parent_id: Option<String>,
    pub conversation_id: Option<String>,
    pub demoted: bool,
    pub important_conversation: bool,
    pub deleted_time: i64,
    pub importance_locked_default_app: bool,
    pub vibration_pattern: Option<Vec<i64>>,
    /// The `VibrationEffect` (carried; `None` = no effect).
    pub vibration_effect: Option<Region>,
}

impl NotificationChannel {
    /// `new NotificationChannel(id, name, importance)` with the Java defaults (NotificationChannel.java fields).
    pub fn new(id: &str, name: &str, importance: i32) -> NotificationChannel {
        NotificationChannel {
            id: Some(id.to_string()),
            name: Some(name.to_string()),
            description: None,
            importance,
            bypass_dnd: false,
            lockscreen_visibility: -1000, // VISIBILITY_NO_OVERRIDE
            sound: Some(Uri::parse("content://settings/system/notification_sound")),
            lights: false,
            user_locked_fields: 0,
            user_visible_task_shown: false,
            vibration_enabled: false,
            show_badge: true,
            deleted: false,
            group: None,
            audio_attributes: Some(AudioAttributes::simple(5, 4)),
            light_color: 0,
            blockable_system: false,
            allow_bubbles: -1, // DEFAULT_ALLOW_BUBBLE
            original_importance: -1000, // IMPORTANCE_UNSPECIFIED
            parent_id: None,
            conversation_id: None,
            demoted: false,
            important_conversation: false,
            deleted_time: -1,
            importance_locked_default_app: false,
            vibration_pattern: None,
            vibration_effect: None,
        }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<NotificationChannel> {
        let id = read_flagged_string(p)?;
        let name = read_flagged_string(p)?;
        let description = read_flagged_string(p)?;
        let importance = p.read_i32()?;
        let bypass_dnd = read_byte_flag(p)? != 0;
        let lockscreen_visibility = p.read_i32()?;
        let sound = if read_byte_flag(p)? != 0 {
            Some(<Uri as Parcelable>::read_from_parcel(p).map_err(rbabi_intent::value::status_to_abi)?)
        } else {
            None
        };
        let lights = read_byte_flag(p)? != 0;
        let user_locked_fields = p.read_i32()?;
        let user_visible_task_shown = read_byte_flag(p)? != 0;
        let vibration_enabled = read_byte_flag(p)? != 0;
        let show_badge = read_byte_flag(p)? != 0;
        let deleted = read_byte_flag(p)? != 0;
        let group = read_flagged_string(p)?;
        let audio_attributes = if p.read_i32()? > 0 { Some(AudioAttributes::read(p)?) } else { None };
        let light_color = p.read_i32()?;
        let blockable_system = read_bool(p)?;
        let allow_bubbles = p.read_i32()?;
        let original_importance = p.read_i32()?;
        let parent_id = p.read_string16()?;
        let conversation_id = p.read_string16()?;
        let demoted = read_bool(p)?;
        let important_conversation = read_bool(p)?;
        let deleted_time = p.read_i64()?;
        let importance_locked_default_app = read_bool(p)?;
        let vibration_pattern = p.read_i64_array()?;
        // notification_channel_vibration_effect_api = true
        let vibration_effect = if p.read_i32()? != 0 { Some(capture_with(p, skip_vibration_effect)?.1) } else { None };
        Ok(NotificationChannel {
            id,
            name,
            description,
            importance,
            bypass_dnd,
            lockscreen_visibility,
            sound,
            lights,
            user_locked_fields,
            user_visible_task_shown,
            vibration_enabled,
            show_badge,
            deleted,
            group,
            audio_attributes,
            light_color,
            blockable_system,
            allow_bubbles,
            original_importance,
            parent_id,
            conversation_id,
            demoted,
            important_conversation,
            deleted_time,
            importance_locked_default_app,
            vibration_pattern,
            vibration_effect,
        })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_flagged_string(p, self.id.as_deref());
        write_flagged_string(p, self.name.as_deref());
        write_flagged_string(p, self.description.as_deref());
        p.write_i32(self.importance);
        write_byte_flag(p, self.bypass_dnd);
        p.write_i32(self.lockscreen_visibility);
        match &self.sound {
            None => p.write_i32(0),
            Some(u) => {
                p.write_i32(1);
                u.write_to_parcel(p);
            }
        }
        write_byte_flag(p, self.lights);
        p.write_i32(self.user_locked_fields);
        write_byte_flag(p, self.user_visible_task_shown);
        write_byte_flag(p, self.vibration_enabled);
        write_byte_flag(p, self.show_badge);
        write_byte_flag(p, self.deleted);
        write_flagged_string(p, self.group.as_deref());
        match &self.audio_attributes {
            None => p.write_i32(0),
            Some(a) => {
                p.write_i32(1);
                a.write(p)?;
            }
        }
        p.write_i32(self.light_color);
        write_bool(p, self.blockable_system);
        p.write_i32(self.allow_bubbles);
        p.write_i32(self.original_importance);
        p.write_string16(self.parent_id.as_deref());
        p.write_string16(self.conversation_id.as_deref());
        write_bool(p, self.demoted);
        write_bool(p, self.important_conversation);
        p.write_i64(self.deleted_time);
        write_bool(p, self.importance_locked_default_app);
        p.write_i64_array(self.vibration_pattern.as_deref());
        match &self.vibration_effect {
            None => p.write_i32(0),
            Some(r) => {
                p.write_i32(1);
                r.write(p)?;
            }
        }
        Ok(())
    }
}
crate::impl_parcelable!(NotificationChannel);

#[derive(Debug, Clone, PartialEq)]
pub struct NotificationChannelGroup {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    /// `mChannels`: `None` = not written (the reader makes an empty list).
    pub channels: Option<Vec<NotificationChannel>>,
    pub blocked: bool,
    pub user_locked_fields: i32,
}

impl NotificationChannelGroup {
    pub fn new(id: &str, name: &str) -> NotificationChannelGroup {
        NotificationChannelGroup {
            id: Some(id.to_string()),
            name: Some(name.to_string()),
            description: None,
            channels: Some(vec![]),
            blocked: false,
            user_locked_fields: 0,
        }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<NotificationChannelGroup> {
        let id = read_flagged_string(p)?;
        let name = read_flagged_string(p)?;
        let description = read_flagged_string(p)?;
        let channels = if read_byte_flag(p)? != 0 {
            // readParcelable(loader, ParceledListSlice.class): class name, then CREATOR.createFromParcel
            let cls = p.read_string16()?.ok_or_else(|| AbiError::bad("null ParceledListSlice class name"))?;
            if cls != PARCELED_LIST_SLICE_CLASS {
                return Err(AbiError::bad(format!("NotificationChannelGroup.channels: unexpected class {cls}")));
            }
            Some(ParceledListSlice::<NotificationChannel>::read_checked(p)?.items)
        } else {
            None
        };
        Ok(NotificationChannelGroup { id, name, description, channels, blocked: read_bool(p)?, user_locked_fields: p.read_i32()? })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_flagged_string(p, self.id.as_deref());
        write_flagged_string(p, self.name.as_deref());
        write_flagged_string(p, self.description.as_deref());
        match &self.channels {
            None => p.write_i32(0),
            Some(c) => {
                p.write_i32(1);
                p.write_string16(Some(PARCELED_LIST_SLICE_CLASS));
                ParceledListSlice::new(CHANNEL_CLASS, c.clone()).write_inline(p);
            }
        }
        write_bool(p, self.blocked);
        p.write_i32(self.user_locked_fields);
        Ok(())
    }
}
crate::impl_parcelable!(NotificationChannelGroup);

/// `ParceledListSlice<T>` as an AIDL `ParceledListSlice` return value / `in` parameter is a typed object
/// (`int 1` + the slice) in the Java stub; this writes the slice itself with the element class name.
pub fn write_slice<T: Parcelable>(p: &mut Parcel, class: &str, items: Vec<T>) {
    ParceledListSlice::new(class, items).write_inline(p);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_golden_layout() {
        let mut c = NotificationChannel::new("c1", "Chat", 3);
        c.sound = None;
        c.audio_attributes = None;
        c.vibration_pattern = Some(vec![5]);
        c.deleted_time = -1;
        let mut p = Parcel::new();
        c.write(&mut p).unwrap();
        let w = |v: &[i32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let s16 = |s: &str| {
            let mut v: Vec<u8> = (s.len() as i32).to_le_bytes().to_vec();
            for ch in s.encode_utf16() {
                v.extend(ch.to_le_bytes());
            }
            v.extend([0, 0]);
            while v.len() % 4 != 0 {
                v.push(0);
            }
            v
        };
        let mut want = w(&[1]);
        want.extend(s16("c1"));
        want.extend(w(&[1]));
        want.extend(s16("Chat"));
        want.extend(w(&[0])); // no description
        want.extend(w(&[3, 0, -1000])); // importance, bypassDnd, lockscreenVisibility
        want.extend(w(&[0])); // sound
        want.extend(w(&[0, 0, 0, 0, 1, 0])); // lights, userLockedFields, userVisibleTaskShown, vibrationEnabled, showBadge, deleted
        want.extend(w(&[0])); // group
        want.extend(w(&[0])); // audio attributes
        want.extend(w(&[0, 0, -1, -1000])); // lightColor, blockableSystem, allowBubbles, originalImportance
        want.extend(w(&[-1, -1])); // parentId, conversationId (String16 null)
        want.extend(w(&[0, 0])); // demoted, importantConvo
        want.extend(w(&[-1, -1, 0])); // deletedTime (long -1), importanceLockedDefaultApp
        want.extend(w(&[1, 5, 0])); // vibrationPattern long[1] = {5}
        want.extend(w(&[0])); // vibration effect absent
        assert_eq!(p.data(), &want[..], "got {}", p.hex());
        p.rewind();
        assert_eq!(NotificationChannel::read(&mut p).unwrap(), c);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn channel_with_effect_roundtrips() {
        let mut c = NotificationChannel::new("c", "n", 4);
        // VibrationEffect.Composed: token 1, writeList(0 segments) = int 0, repeat index -1
        let mut e = Parcel::new();
        e.write_i32(1);
        e.write_i32(0);
        e.write_i32(-1);
        let n = e.data_size();
        c.vibration_effect = Some(Region::capture(&e, 0, n).unwrap());
        let mut p = Parcel::new();
        c.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = NotificationChannel::read(&mut p).unwrap();
        assert_eq!(r, c);
        assert_eq!(p.data_avail(), 0);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
    }

    #[test]
    fn group_with_channels() {
        let mut g = NotificationChannelGroup::new("g", "Group");
        g.channels = Some(vec![NotificationChannel::new("a", "A", 2), NotificationChannel::new("b", "B", 3)]);
        g.blocked = true;
        g.user_locked_fields = 1;
        let mut p = Parcel::new();
        g.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = NotificationChannelGroup::read(&mut p).unwrap();
        assert_eq!(r, g);
        assert_eq!(p.data_avail(), 0);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
        // the empty group writes ParceledListSlice with count 0 and no class name
        let e = NotificationChannelGroup::new("e", "E");
        let mut p = Parcel::new();
        e.write(&mut p).unwrap();
        p.rewind();
        assert_eq!(NotificationChannelGroup::read(&mut p).unwrap(), e);
    }
}
