//! `NotificationListenerService.Ranking`, `RankingMap` and `NotificationRankingUpdate`.
//!
//! `Ranking.writeToParcel` / `Ranking(Parcel)` (core/java/android/service/notification/NotificationListenerService.java,
//! `PARCEL_VERSION = 2`):
//!
//! ```text
//!   int version(2) String16 key, int rank, boolean isAmbient, boolean matchesInterruptionFilter,
//!   int visibilityOverride, int suppressedVisualEffects, int importance, CharSequence importanceExplanation,
//!   float rankingScore, String16 overrideGroupKey, writeParcelable(NotificationChannel), stringList overridePeople,
//!   typedList<SnoozeCriterion>, boolean showBadge, int userSentiment, boolean hidden, long lastAudiblyAlertedMs,
//!   boolean noisy, typedList<Notification.Action> smartActions, charSequenceList smartReplies, boolean canBubble,
//!   boolean isTextChanged, boolean isConversation, writeParcelable(ShortcutInfo), int rankingAdjustment,
//!   boolean isBubble, int proposedImportance, boolean sensitiveContent, String16 summarization
//! ```
//!
//! `RankingMap` = `int count` + that many Rankings. `NotificationRankingUpdate.writeToParcel` does **not** write the
//! map inline: it (1) moves the smart actions out into a `Bundle` (one `ArrayList<Action>` per key, only for keys that
//! have some), (2) marshals `writeParcelable(RankingMap)` (class name String16 + the map) into a `SharedMemory`
//! (`memfd`, sealed read-only), and writes `writeParcelable(SharedMemory)` (class name "android.os.SharedMemory" + one fd
//! object) followed by `writeBundle(smartActions or null)`. We create a sealed `memfd` the same way and read it with
//! `pread`. A `ShortcutInfo` inside a ranking is refused on read (typed error) and not producible on write
//! (rbnotify never has one: shortcuts are not modelled).

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use rbabi_app::FdHandle;
use rbbinder::Parcel;

use crate::channel::NotificationChannel;
use crate::extras::{Extras, ExtrasBuilder};
use crate::notification::{Action, read_typed_array, write_typed_array};
use crate::text::CharSeq;
use crate::util::*;
use crate::zen::SnoozeCriterion;

pub const PARCEL_VERSION: i32 = 2;
pub const RANKING_MAP_CLASS: &str = "android.service.notification.NotificationListenerService$RankingMap";
pub const SHARED_MEMORY_CLASS: &str = "android.os.SharedMemory";
const ACTION_CLASS: &str = "android.app.Notification$Action";

#[derive(Debug, Clone, PartialEq)]
pub struct Ranking {
    pub key: Option<String>,
    pub rank: i32,
    pub is_ambient: bool,
    pub matches_interruption_filter: bool,
    pub visibility_override: i32,
    pub suppressed_visual_effects: i32,
    pub importance: i32,
    pub importance_explanation: Option<CharSeq>,
    pub ranking_score: f32,
    pub override_group_key: Option<String>,
    pub channel: Option<NotificationChannel>,
    pub override_people: Option<Vec<String>>,
    pub snooze_criteria: Option<Vec<Option<SnoozeCriterion>>>,
    pub show_badge: bool,
    pub user_sentiment: i32,
    pub hidden: bool,
    pub last_audibly_alerted_ms: i64,
    pub noisy: bool,
    pub smart_actions: Option<Vec<Option<Action>>>,
    pub smart_replies: Option<Vec<Option<CharSeq>>>,
    pub can_bubble: bool,
    pub is_text_changed: bool,
    pub is_conversation: bool,
    /// `ShortcutInfo` parcelable: only ever `None` here.
    pub shortcut_info: Option<()>,
    pub ranking_adjustment: i32,
    pub is_bubble: bool,
    pub proposed_importance: i32,
    pub sensitive_content: bool,
    pub summarization: Option<String>,
}

impl Ranking {
    /// A ranking with the values `new Ranking()` has (NotificationListenerService.java:`Ranking()`), for `key`.
    pub fn new(key: &str, rank: i32) -> Ranking {
        Ranking {
            key: Some(key.to_string()),
            rank,
            is_ambient: false,
            matches_interruption_filter: true,
            visibility_override: -1000,
            suppressed_visual_effects: 0,
            importance: 3,
            importance_explanation: None,
            ranking_score: 0.0,
            override_group_key: None,
            channel: None,
            override_people: None,
            snooze_criteria: None,
            show_badge: true,
            user_sentiment: 0,
            hidden: false,
            last_audibly_alerted_ms: -1,
            noisy: false,
            smart_actions: None,
            smart_replies: None,
            can_bubble: false,
            is_text_changed: false,
            is_conversation: false,
            shortcut_info: None,
            ranking_adjustment: 0,
            is_bubble: false,
            proposed_importance: 0,
            sensitive_content: false,
            summarization: None,
        }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<Ranking> {
        let version = p.read_i32()?;
        if version != PARCEL_VERSION {
            return Err(AbiError::bad(format!("malformed Ranking parcel: version {version}, expected {PARCEL_VERSION}")));
        }
        let key = p.read_string16()?;
        let rank = p.read_i32()?;
        let is_ambient = read_bool(p)?;
        let matches_interruption_filter = read_bool(p)?;
        let visibility_override = p.read_i32()?;
        let suppressed_visual_effects = p.read_i32()?;
        let importance = p.read_i32()?;
        let importance_explanation = CharSeq::read(p)?;
        let ranking_score = p.read_f32()?;
        let override_group_key = p.read_string16()?;
        let channel = match p.read_string16()? {
            None => None,
            Some(_) => Some(NotificationChannel::read(p)?),
        };
        let override_people = read_string_list(p)?;
        let snooze_criteria = read_typed_array(p, SnoozeCriterion::read)?;
        let show_badge = read_bool(p)?;
        let user_sentiment = p.read_i32()?;
        let hidden = read_bool(p)?;
        let last_audibly_alerted_ms = p.read_i64()?;
        let noisy = read_bool(p)?;
        let smart_actions = read_typed_array(p, Action::read)?;
        let smart_replies = {
            let n = p.read_i32()?;
            if n < 0 {
                None
            } else {
                let n = check_count(p, n, 8)?;
                let mut v = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    v.push(CharSeq::read(p)?);
                }
                Some(v)
            }
        };
        let can_bubble = read_bool(p)?;
        let is_text_changed = read_bool(p)?;
        let is_conversation = read_bool(p)?;
        if p.read_string16()?.is_some() {
            return Err(AbiError::unsupported("Ranking.shortcutInfo (android.content.pm.ShortcutInfo) is not supported"));
        }
        Ok(Ranking {
            key,
            rank,
            is_ambient,
            matches_interruption_filter,
            visibility_override,
            suppressed_visual_effects,
            importance,
            importance_explanation,
            ranking_score,
            override_group_key,
            channel,
            override_people,
            snooze_criteria,
            show_badge,
            user_sentiment,
            hidden,
            last_audibly_alerted_ms,
            noisy,
            smart_actions,
            smart_replies,
            can_bubble,
            is_text_changed,
            is_conversation,
            shortcut_info: None,
            ranking_adjustment: p.read_i32()?,
            is_bubble: read_bool(p)?,
            proposed_importance: p.read_i32()?,
            sensitive_content: read_bool(p)?,
            summarization: p.read_string16()?,
        })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(PARCEL_VERSION);
        p.write_string16(self.key.as_deref());
        p.write_i32(self.rank);
        write_bool(p, self.is_ambient);
        write_bool(p, self.matches_interruption_filter);
        p.write_i32(self.visibility_override);
        p.write_i32(self.suppressed_visual_effects);
        p.write_i32(self.importance);
        CharSeq::write(self.importance_explanation.as_ref(), p);
        p.write_f32(self.ranking_score);
        p.write_string16(self.override_group_key.as_deref());
        match &self.channel {
            None => p.write_string16(None),
            Some(c) => {
                p.write_string16(Some(crate::channel::CHANNEL_CLASS));
                c.write(p)?;
            }
        }
        write_string_list(p, self.override_people.as_deref());
        write_typed_array(p, self.snooze_criteria.as_deref(), |s, p| s.write(p))?;
        write_bool(p, self.show_badge);
        p.write_i32(self.user_sentiment);
        write_bool(p, self.hidden);
        p.write_i64(self.last_audibly_alerted_ms);
        write_bool(p, self.noisy);
        write_typed_array(p, self.smart_actions.as_deref(), |a, p| a.write(p))?;
        match &self.smart_replies {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for c in v {
                    CharSeq::write(c.as_ref(), p);
                }
            }
        }
        write_bool(p, self.can_bubble);
        write_bool(p, self.is_text_changed);
        write_bool(p, self.is_conversation);
        p.write_string16(None); // shortcutInfo
        p.write_i32(self.ranking_adjustment);
        write_bool(p, self.is_bubble);
        p.write_i32(self.proposed_importance);
        write_bool(p, self.sensitive_content);
        p.write_string16(self.summarization.as_deref());
        Ok(())
    }
}
crate::impl_parcelable!(Ranking);

/// `NotificationListenerService.RankingMap`: `int count` + Rankings (the class name of `writeParcelable` is added by
/// [`RankingUpdate`] when it marshals into shared memory).
pub fn write_ranking_map(p: &mut Parcel, rankings: &[Ranking]) -> AbiResult<()> {
    p.write_i32(rankings.len() as i32);
    for r in rankings {
        r.write(p)?;
    }
    Ok(())
}
pub fn read_ranking_map(p: &mut Parcel) -> AbiResult<Vec<Ranking>> {
    let n = p.read_i32()?;
    let n = check_count(p, n, 16)?;
    let mut v = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        v.push(Ranking::read(p)?);
    }
    Ok(v)
}

/// `NotificationRankingUpdate`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RankingUpdate {
    pub rankings: Vec<Ranking>,
}

impl RankingUpdate {
    /// The bytes of the shared memory: `writeParcelable(RankingMap)` of the rankings without their smart actions.
    pub fn marshal_map(&self) -> AbiResult<Vec<u8>> {
        let mut m = Parcel::new();
        m.write_string16(Some(RANKING_MAP_CLASS));
        let stripped: Vec<Ranking> = self.rankings.iter().map(|r| Ranking { smart_actions: None, ..r.clone() }).collect();
        write_ranking_map(&mut m, &stripped)?;
        Ok(m.data().to_vec())
    }

    /// The smart-actions bundle (`writeBundle(null)` when no ranking has any).
    pub fn smart_actions_bundle(&self) -> AbiResult<Option<Extras>> {
        let mut b = ExtrasBuilder::new();
        let mut any = false;
        for r in &self.rankings {
            let acts: Vec<&Action> = r.smart_actions.iter().flatten().flatten().collect();
            if acts.is_empty() {
                continue;
            }
            any = true;
            let key = r.key.clone().unwrap_or_default();
            let mut err = None;
            b = b.list(&key, acts.len(), |p| {
                for a in &acts {
                    // writeValue(Parcelable): tag 4, length, class name, data
                    p.write_i32(crate::extras::VAL_PARCELABLE);
                    let lp = p.data_position();
                    p.write_i32(-1);
                    let s = p.data_position();
                    p.write_string16(Some(ACTION_CLASS));
                    if let Err(e) = a.write(p) {
                        err = Some(e);
                    }
                    let e = p.data_position();
                    p.set_data_position(lp).unwrap();
                    p.write_i32((e - s) as i32);
                    p.set_data_position(e).unwrap();
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
        }
        Ok(if any { Some(b.build()) } else { None })
    }

    /// `NotificationRankingUpdate.writeToParcel` (:140).
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        let payload = self.marshal_map()?;
        let fd = create_sealed_memfd(&payload)?;
        p.write_string16(Some(SHARED_MEMORY_CLASS));
        FdHandle::new(fd).write(p).map_err(|st| AbiError::new(st, "NotificationRankingUpdate: writing the shared memory fd"))?;
        Extras::write(self.smart_actions_bundle()?.as_ref(), p)
    }

    /// `NotificationRankingUpdate(Parcel)` (:62): `None` if the shared memory could not be read (Java's `mRankingMap
    /// = null`).
    pub fn read(p: &mut Parcel) -> AbiResult<Option<RankingUpdate>> {
        let Some(cls) = p.read_string16()? else {
            return Err(AbiError::bad("NotificationRankingUpdate: null SharedMemory"));
        };
        if cls != SHARED_MEMORY_CLASS {
            return Err(AbiError::bad(format!("NotificationRankingUpdate: unexpected class {cls}")));
        }
        let fd = FdHandle::read(p)?;
        let smart = Extras::read(p)?;
        let payload = read_all_from_fd(&fd)?;
        let mut m = Parcel::from_bytes(payload);
        let name = m.read_string16()?;
        if name.as_deref() != Some(RANKING_MAP_CLASS) {
            return Err(AbiError::bad(format!("NotificationRankingUpdate: shared memory holds {name:?}")));
        }
        let mut rankings = read_ranking_map(&mut m)?;
        if let Some(b) = smart {
            for r in &mut rankings {
                let Some(key) = r.key.clone() else { continue };
                if let Some(items) = b.get_parcelable_list(&key) {
                    let mut acts = vec![];
                    for (_cls, region) in items {
                        let mut rp = region.reader()?;
                        acts.push(Some(Action::read(&mut rp)?));
                    }
                    r.smart_actions = Some(acts);
                }
            }
        }
        Ok(Some(RankingUpdate { rankings }))
    }
}

/// A `memfd` holding `data`, sealed against growing, shrinking and writing (`SharedMemory.create` +
/// `setProtect(PROT_READ)`).
pub fn create_sealed_memfd(data: &[u8]) -> AbiResult<OwnedFd> {
    // SAFETY: memfd_create takes a NUL terminated name and flags; it returns a fresh descriptor or -1.
    let raw = unsafe {
        libc::memfd_create(c"NotificationRankingUpdatedSharedMemory".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
    };
    if raw < 0 {
        return Err(AbiError::new(rbbinder::status::NO_MEMORY, format!("memfd_create: {}", std::io::Error::last_os_error())));
    }
    // SAFETY: `raw` is a descriptor we just created and own.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut off = 0usize;
    while off < data.len() {
        // SAFETY: the buffer range is inside `data`; the fd is valid.
        let n = unsafe { libc::pwrite(fd.as_raw_fd(), data[off..].as_ptr().cast(), data.len() - off, off as libc::off_t) };
        if n <= 0 {
            return Err(AbiError::new(rbbinder::status::NO_MEMORY, format!("pwrite: {}", std::io::Error::last_os_error())));
        }
        off += n as usize;
    }
    // SAFETY: plain fcntl on our descriptor.
    let r = unsafe {
        libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE)
    };
    if r < 0 {
        return Err(AbiError::new(rbbinder::status::NO_MEMORY, format!("F_ADD_SEALS: {}", std::io::Error::last_os_error())));
    }
    Ok(fd)
}

/// Reads the whole file behind a descriptor with `pread` (no mapping).
pub fn read_all_from_fd(fd: &FdHandle) -> AbiResult<Vec<u8>> {
    // SAFETY: `st` is fully written by a successful fstat.
    let size = unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd.0.as_raw_fd(), &mut st) != 0 {
            return Err(AbiError::new(rbbinder::status::BAD_VALUE, "fstat on the shared memory failed"));
        }
        st.st_size as usize
    };
    if size > 64 << 20 {
        return Err(AbiError::bad("shared memory region too large"));
    }
    let mut out = vec![0u8; size];
    let mut off = 0;
    while off < size {
        // SAFETY: range inside `out`, valid fd.
        let n = unsafe { libc::pread(fd.0.as_raw_fd(), out[off..].as_mut_ptr().cast(), size - off, off as libc::off_t) };
        if n <= 0 {
            return Err(AbiError::bad("short read of the shared memory"));
        }
        off += n as usize;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranking(key: &str, rank: i32) -> Ranking {
        let mut r = Ranking::new(key, rank);
        r.channel = Some(NotificationChannel::new("c", "Chan", 3));
        r.importance_explanation = Some("app".into());
        r.override_group_key = Some("ranker_group".into());
        r.last_audibly_alerted_ms = 123456789;
        r.noisy = true;
        r.summarization = Some("sum".into());
        r
    }

    #[test]
    fn ranking_roundtrip_and_version() {
        let r = ranking("0|com.a|1|null|10001", 0);
        let mut p = Parcel::new();
        r.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        assert_eq!(&bytes[..4], &[2, 0, 0, 0], "PARCEL_VERSION");
        p.rewind();
        assert_eq!(Ranking::read(&mut p).unwrap(), r);
        assert_eq!(p.data_avail(), 0);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
        // a wrong version is the Java IllegalArgumentException text
        let mut bad = Parcel::from_bytes(vec![3, 0, 0, 0]);
        assert!(Ranking::read(&mut bad).unwrap_err().message.contains("malformed Ranking parcel"));
    }

    #[test]
    fn update_goes_through_a_sealed_memfd() {
        let mut a = ranking("k1", 0);
        let mut act = Action::new("Smart");
        act.extras = Some(Extras::empty());
        a.smart_actions = Some(vec![Some(act)]);
        let u = RankingUpdate { rankings: vec![a, ranking("k2", 1)] };
        let mut p = Parcel::new();
        u.write(&mut p).unwrap();
        assert!(take_write_error().is_none());
        assert!(p.has_file_descriptors());
        // layout: String16 class name, fd object (24), bundle
        p.rewind();
        let r = RankingUpdate::read(&mut p).unwrap().unwrap();
        assert_eq!(r, u);
        assert_eq!(p.data_avail(), 0);
        // no smart actions at all -> writeBundle(null) = -1 as the last word
        let u2 = RankingUpdate { rankings: vec![ranking("k", 0)] };
        let mut p2 = Parcel::new();
        u2.write(&mut p2).unwrap();
        let d = p2.data();
        assert_eq!(&d[d.len() - 4..], &[255, 255, 255, 255]);
    }

    #[test]
    fn sealed_memfd_cannot_be_written() {
        let fd = create_sealed_memfd(b"abcd").unwrap();
        let h = FdHandle::new(fd);
        assert_eq!(read_all_from_fd(&h).unwrap(), b"abcd");
        // SAFETY: writing to a sealed memfd must fail with EPERM
        let n = unsafe { libc::pwrite(h.0.as_raw_fd(), b"x".as_ptr().cast(), 1, 0) };
        assert_eq!(n, -1);
    }

    #[test]
    fn shortcut_info_is_a_typed_error() {
        let r = ranking("k", 0);
        let mut p = Parcel::new();
        r.write(&mut p).unwrap();
        // replace the trailing `writeString(null)` of shortcutInfo (the 6th word from the end... find it by
        // writing a non-null class name instead)
        let mut q = Parcel::new();
        let mut r2 = r.clone();
        r2.summarization = None;
        r2.write(&mut q).unwrap();
        let bytes = q.data().to_vec();
        // words from the end: summarization(-1), sensitive, proposedImportance, isBubble, rankingAdjustment, shortcut(-1)
        let at = bytes.len() - 6 * 4;
        assert_eq!(&bytes[at..at + 4], &[255, 255, 255, 255]);
        let mut patched = bytes[..at].to_vec();
        patched.extend([1, 0, 0, 0, b'X', 0, 0, 0]); // class name "X"
        patched.extend(&bytes[at + 4..]);
        let mut pp = Parcel::from_bytes(patched);
        assert!(Ranking::read(&mut pp).unwrap_err().message.contains("ShortcutInfo"));
    }
}

impl rbbinder::Parcelable for RankingUpdate {
    fn write_to_parcel(&self, p: &mut Parcel) {
        if let Err(e) = self.write(p) {
            note_write_error_pub(e);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> rbbinder::PResult<Self> {
        match Self::read(p) {
            Ok(Some(u)) => Ok(u),
            Ok(None) => Err(rbbinder::status::UNEXPECTED_NULL),
            Err(e) => Err(to_status_pub(e)),
        }
    }
}
