//! The parcelables of `IAppOpsService` and its callbacks.
//!
//! Sources (android16-qpr2-release, `frameworks/base/core/java/`):
//! `android/app/AppOpsManager.java` (`PackageOps` :3777/3819, `OpEventProxyInfo` :3858/3990, `NoteOpEvent` :4067/4177,
//! `LongSparseArrayParceling` :4650, `AttributedOpEntry` :4258/4764, `OpEntry` :4846/5392, `makeKey` :895),
//! `android/app/SyncNotedAppOp.java:208`, `android/app/AsyncNotedAppOp.java:218`, `android/os/PackageTagsList.java:188,207`,
//! `com/android/internal/app/MessageSamplingConfig.java:119`, `android/app/RuntimeAppOpAccessMessage.java:160`.
//!
//! `@DataClass` generated parcelling writes a `byte` of presence flags first (a `byte` is an int32 on the wire) and the
//! non-null optional fields after the fixed ones; the flag values are quoted in each type.

use rbabi_app::util::{read_value_parcelable, write_value_parcelable};
use rbabi_intent::{NamedParcelable, java_string_hash};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::wire::*;

/// `AppOpsManager.makeKey(uidState, flags)` = `(uidState << 31) | flags` (AppOpsManager.java:895, `UID_STATE_OFFSET = 31`).
pub fn make_key(uid_state: i32, flags: i32) -> i64 {
    ((uid_state as i64) << 31) | (flags as i64)
}
/// `extractUidStateFromKey`.
pub fn key_uid_state(key: i64) -> i32 {
    (key >> 31) as i32
}
/// `extractFlagsFromKey`.
pub fn key_flags(key: i64) -> i32 {
    key as i32
}

/// `AppOpsManager.OpEventProxyInfo` (AppOpsManager.java:3990). Flags: `0x2` package, `0x4` tag, `0x8` device id (always set when
/// written by Android 16). Wire: `byte flg`, `int uid`, `[String pkg]`, `[String tag]`, `String deviceId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpEventProxyInfo {
    pub uid: i32,
    pub package_name: Option<String>,
    pub attribution_tag: Option<String>,
    /// Persistent device id (`"default:0"` for the default device).
    pub device_id: String,
}

impl OpEventProxyInfo {
    pub fn new(uid: i32, package_name: Option<&str>, attribution_tag: Option<&str>) -> Self {
        OpEventProxyInfo {
            uid,
            package_name: package_name.map(str::to_string),
            attribution_tag: attribution_tag.map(str::to_string),
            device_id: PERSISTENT_DEVICE_ID_DEFAULT.to_string(),
        }
    }
}

impl Parcelable for OpEventProxyInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut flg = 0x8u8;
        if self.package_name.is_some() {
            flg |= 0x2;
        }
        if self.attribution_tag.is_some() {
            flg |= 0x4;
        }
        write_byte(p, flg);
        p.write_i32(self.uid);
        if let Some(s) = &self.package_name {
            p.write_str16(s);
        }
        if let Some(s) = &self.attribution_tag {
            p.write_str16(s);
        }
        p.write_str16(&self.device_id);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = read_byte(p)?;
        let uid = p.read_i32()?;
        let package_name = if flg & 0x2 != 0 { rs(p)? } else { None };
        let attribution_tag = if flg & 0x4 != 0 { rs(p)? } else { None };
        let device_id = if flg & 0x8 != 0 {
            p.read_str16()?
        } else {
            PERSISTENT_DEVICE_ID_DEFAULT.to_string()
        };
        Ok(OpEventProxyInfo { uid, package_name, attribution_tag, device_id })
    }
}
impl NamedParcelable for OpEventProxyInfo {
    const CLASS_NAME: &'static str = "android.app.AppOpsManager$OpEventProxyInfo";
}

/// `AppOpsManager.NoteOpEvent` (AppOpsManager.java:4177). Flag `0x4` proxy. Wire: `byte flg`, `long noteTime`,
/// `long duration`, `[typed object proxy]` (`writeTypedObject`: `int 1` + the proxy info).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteOpEvent {
    pub note_time: i64,
    /// `-1` unless the event is a (finished or running) `startOp`.
    pub duration: i64,
    pub proxy: Option<OpEventProxyInfo>,
}

impl Parcelable for NoteOpEvent {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_byte(p, if self.proxy.is_some() { 0x4 } else { 0 });
        p.write_i64(self.note_time);
        p.write_i64(self.duration);
        if let Some(px) = &self.proxy {
            p.write_i32(1);
            px.write_to_parcel(p);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = read_byte(p)?;
        let note_time = p.read_i64()?;
        let duration = p.read_i64()?;
        let proxy = if flg & 0x4 != 0 && p.read_i32()? != 0 {
            Some(OpEventProxyInfo::read_from_parcel(p)?)
        } else {
            None
        };
        Ok(NoteOpEvent { note_time, duration, proxy })
    }
}
impl NamedParcelable for NoteOpEvent {
    const CLASS_NAME: &'static str = "android.app.AppOpsManager$NoteOpEvent";
}

/// `LongSparseArrayParceling.parcel` (AppOpsManager.java:4653): `int -1` for null, else `int N` and per entry
/// `long key` + `writeParcelable(value)` (String16 class name, then the event). Entries are written in ascending key order
/// (`LongSparseArray`).
fn write_events(p: &mut Parcel, ev: &Option<Vec<(i64, NoteOpEvent)>>) {
    match ev {
        None => p.write_i32(-1),
        Some(v) => {
            let mut v: Vec<&(i64, NoteOpEvent)> = v.iter().collect();
            v.sort_by_key(|e| e.0);
            p.write_i32(v.len() as i32);
            for (k, e) in v {
                p.write_i64(*k);
                p.write_str16(NoteOpEvent::CLASS_NAME);
                e.write_to_parcel(p);
            }
        }
    }
}

fn read_events(p: &mut Parcel) -> PResult<Option<Vec<(i64, NoteOpEvent)>>> {
    let n = p.read_i32()?;
    if n == -1 {
        return Ok(None);
    }
    let n = count(p, n, 12)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let k = p.read_i64()?;
        match p.read_string16()? {
            Some(c) if c == NoteOpEvent::CLASS_NAME => {}
            _ => return Err(BAD_TYPE),
        }
        out.push((k, NoteOpEvent::read_from_parcel(p)?));
    }
    Ok(Some(out))
}

/// `AppOpsManager.AttributedOpEntry` (AppOpsManager.java:4764). Flags `0x2` running, `0x4` access events present, `0x8` reject
/// events present. Wire: `byte flg`, `int op`, access events, reject events (see [`make_key`] for the keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributedOpEntry {
    pub op: i32,
    pub running: bool,
    pub access_events: Option<Vec<(i64, NoteOpEvent)>>,
    pub reject_events: Option<Vec<(i64, NoteOpEvent)>>,
}

impl Parcelable for AttributedOpEntry {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut flg = 0u8;
        if self.running {
            flg |= 0x2;
        }
        if self.access_events.is_some() {
            flg |= 0x4;
        }
        if self.reject_events.is_some() {
            flg |= 0x8;
        }
        write_byte(p, flg);
        p.write_i32(self.op);
        write_events(p, &self.access_events);
        write_events(p, &self.reject_events);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = read_byte(p)?;
        let op = p.read_i32()?;
        Ok(AttributedOpEntry {
            op,
            running: flg & 0x2 != 0,
            access_events: read_events(p)?,
            reject_events: read_events(p)?,
        })
    }
}
impl NamedParcelable for AttributedOpEntry {
    const CLASS_NAME: &'static str = "android.app.AppOpsManager$AttributedOpEntry";
}

/// `AppOpsManager.OpEntry` (AppOpsManager.java:5392): `int op`, `int mode`, `writeMap(attributedOpEntries)`:
/// `int N`, then per entry `writeValue(key)` (`VAL_STRING` + String16, or `VAL_NULL` for the null attribution tag) and
/// `writeValue(entry)` (`VAL_PARCELABLE`, length-prefixed: `int len`, class name, entry; Parcel.java:2645, 5153).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpEntry {
    pub op: i32,
    pub mode: i32,
    /// Attribution tag (null = the default tag) -> entry, in map order.
    pub attributed: Vec<(Option<String>, AttributedOpEntry)>,
}

impl Parcelable for OpEntry {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.op);
        p.write_i32(self.mode);
        p.write_i32(self.attributed.len() as i32);
        for (k, e) in &self.attributed {
            write_value_string(p, k.as_deref());
            write_value_parcelable(p, AttributedOpEntry::CLASS_NAME, |p| e.write_to_parcel(p));
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let op = p.read_i32()?;
        let mode = p.read_i32()?;
        let n = p.read_i32()?;
        let n = if n < 0 { 0 } else { count(p, n, 8)? };
        let mut attributed = Vec::with_capacity(n.min(16));
        for _ in 0..n {
            let k = read_value_string(p)?;
            let e = read_value_parcelable(p, AttributedOpEntry::CLASS_NAME, AttributedOpEntry::read_from_parcel)?;
            attributed.push((k, e));
        }
        Ok(OpEntry { op, mode, attributed })
    }
}
impl NamedParcelable for OpEntry {
    const CLASS_NAME: &'static str = "android.app.AppOpsManager$OpEntry";
}

/// `AppOpsManager.PackageOps` (AppOpsManager.java:3819): `writeString(packageName)`, `int uid`, `int N`, then each
/// `OpEntry.writeToParcel` **without** a typed-object marker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageOps {
    pub package_name: String,
    pub uid: i32,
    pub ops: Vec<OpEntry>,
}

impl Parcelable for PackageOps {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(&self.package_name);
        p.write_i32(self.uid);
        p.write_i32(self.ops.len() as i32);
        for e in &self.ops {
            e.write_to_parcel(p);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let package_name = p.read_str16()?;
        let uid = p.read_i32()?;
        let n = p.read_i32()?;
        let n = if n < 0 { 0 } else { count(p, n, 12)? };
        let mut ops = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            ops.push(OpEntry::read_from_parcel(p)?);
        }
        Ok(PackageOps { package_name, uid, ops })
    }
}
impl NamedParcelable for PackageOps {
    const CLASS_NAME: &'static str = "android.app.AppOpsManager$PackageOps";
}

/// `android.app.SyncNotedAppOp` (SyncNotedAppOp.java:208). Flags `0x4` attributionTag, `0x8` packageName. Wire:
/// `byte flg`, `int opMode`, `int opCode`, `[String attributionTag]`, `[String packageName]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncNotedAppOp {
    pub op_mode: i32,
    pub op_code: i32,
    pub attribution_tag: Option<String>,
    pub package_name: Option<String>,
}

impl Parcelable for SyncNotedAppOp {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut flg = 0u8;
        if self.attribution_tag.is_some() {
            flg |= 0x4;
        }
        if self.package_name.is_some() {
            flg |= 0x8;
        }
        write_byte(p, flg);
        p.write_i32(self.op_mode);
        p.write_i32(self.op_code);
        if let Some(s) = &self.attribution_tag {
            p.write_str16(s);
        }
        if let Some(s) = &self.package_name {
            p.write_str16(s);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = read_byte(p)?;
        let op_mode = p.read_i32()?;
        let op_code = p.read_i32()?;
        let attribution_tag = if flg & 0x4 != 0 { rs(p)? } else { None };
        let package_name = if flg & 0x8 != 0 { rs(p)? } else { None };
        Ok(SyncNotedAppOp { op_mode, op_code, attribution_tag, package_name })
    }
}
impl NamedParcelable for SyncNotedAppOp {
    const CLASS_NAME: &'static str = "android.app.SyncNotedAppOp";
}

/// `android.app.AsyncNotedAppOp` (AsyncNotedAppOp.java:218). Flag `0x4` attributionTag. Wire: `byte flg`, `int opCode`,
/// `int notingUid`, `[String attributionTag]`, `String message`, `long time`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AsyncNotedAppOp {
    pub op_code: i32,
    pub noting_uid: i32,
    pub attribution_tag: Option<String>,
    pub message: String,
    pub time: i64,
}

impl Parcelable for AsyncNotedAppOp {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_byte(p, if self.attribution_tag.is_some() { 0x4 } else { 0 });
        p.write_i32(self.op_code);
        p.write_i32(self.noting_uid);
        if let Some(s) = &self.attribution_tag {
            p.write_str16(s);
        }
        p.write_str16(&self.message);
        p.write_i64(self.time);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = read_byte(p)?;
        let op_code = p.read_i32()?;
        let noting_uid = p.read_i32()?;
        let attribution_tag = if flg & 0x4 != 0 { rs(p)? } else { None };
        let message = p.read_str16()?;
        let time = p.read_i64()?;
        Ok(AsyncNotedAppOp { op_code, noting_uid, attribution_tag, message, time })
    }
}
impl NamedParcelable for AsyncNotedAppOp {
    const CLASS_NAME: &'static str = "android.app.AsyncNotedAppOp";
}

/// `android.os.PackageTagsList` (PackageTagsList.java:207, creator :188): `int N` then per package
/// `writeString8(package)` and `writeArraySet(tags)` (`int M` or -1, each tag `writeValue`: `VAL_STRING` + String16, or
/// `VAL_NULL` for the null tag). The model is a list of `(package, tags)`; an empty tag list means every tag. Both
/// `ArrayMap` and `ArraySet` iterate by ascending `String.hashCode()` (null = 0), which is how this type writes them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageTagsList {
    pub packages: Vec<(String, Vec<Option<String>>)>,
}

fn tag_hash(t: &Option<String>) -> i32 {
    t.as_deref().map_or(0, java_string_hash)
}

impl Parcelable for PackageTagsList {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut pk: Vec<&(String, Vec<Option<String>>)> = self.packages.iter().collect();
        pk.sort_by_key(|e| java_string_hash(&e.0));
        p.write_i32(pk.len() as i32);
        for (name, tags) in pk {
            p.write_string8(Some(name));
            let mut t: Vec<&Option<String>> = tags.iter().collect();
            t.sort_by_key(|x| tag_hash(x));
            p.write_i32(t.len() as i32);
            for tag in t {
                write_value_string(p, tag.as_deref());
            }
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let n = p.read_i32()?;
        let n = if n < 0 { 0 } else { count(p, n, 8)? };
        let mut packages = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let name = p.read_string8()?.ok_or(BAD_VALUE)?;
            let m = p.read_i32()?;
            let m = if m < 0 { 0 } else { count(p, m, 4)? };
            let mut tags = Vec::with_capacity(m.min(16));
            for _ in 0..m {
                tags.push(read_value_string(p)?);
            }
            packages.push((name, tags));
        }
        Ok(PackageTagsList { packages })
    }
}
impl NamedParcelable for PackageTagsList {
    const CLASS_NAME: &'static str = "android.os.PackageTagsList";
}

/// `com.android.internal.app.MessageSamplingConfig` (MessageSamplingConfig.java:119): `int sampledOpCode`,
/// `int acceptableLeftDistance`, `long expirationTimeSinceBootMillis`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MessageSamplingConfig {
    pub sampled_op_code: i32,
    pub acceptable_left_distance: i32,
    pub expiration_time_since_boot_millis: i64,
}

impl Parcelable for MessageSamplingConfig {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.sampled_op_code);
        p.write_i32(self.acceptable_left_distance);
        p.write_i64(self.expiration_time_since_boot_millis);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(MessageSamplingConfig {
            sampled_op_code: p.read_i32()?,
            acceptable_left_distance: p.read_i32()?,
            expiration_time_since_boot_millis: p.read_i64()?,
        })
    }
}
impl NamedParcelable for MessageSamplingConfig {
    const CLASS_NAME: &'static str = "com.android.internal.app.MessageSamplingConfig";
}

/// `android.app.RuntimeAppOpAccessMessage` (RuntimeAppOpAccessMessage.java:160). Flag `0x8` attributionTag. Wire: `byte flg`,
/// `int uid`, `int opCode`, `String packageName`, `[String attributionTag]`, `String message`, `int samplingStrategy`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeAppOpAccessMessage {
    pub uid: i32,
    pub op_code: i32,
    pub package_name: String,
    pub attribution_tag: Option<String>,
    pub message: String,
    pub sampling_strategy: i32,
}

impl Parcelable for RuntimeAppOpAccessMessage {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_byte(p, if self.attribution_tag.is_some() { 0x8 } else { 0 });
        p.write_i32(self.uid);
        p.write_i32(self.op_code);
        p.write_str16(&self.package_name);
        if let Some(s) = &self.attribution_tag {
            p.write_str16(s);
        }
        p.write_str16(&self.message);
        p.write_i32(self.sampling_strategy);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = read_byte(p)?;
        let uid = p.read_i32()?;
        let op_code = p.read_i32()?;
        let package_name = p.read_str16()?;
        let attribution_tag = if flg & 0x8 != 0 { rs(p)? } else { None };
        let message = p.read_str16()?;
        let sampling_strategy = p.read_i32()?;
        Ok(RuntimeAppOpAccessMessage { uid, op_code, package_name, attribution_tag, message, sampling_strategy })
    }
}
impl NamedParcelable for RuntimeAppOpAccessMessage {
    const CLASS_NAME: &'static str = "android.app.RuntimeAppOpAccessMessage";
}

/// `AppOpsManager.NotedOp` (AppOpsManager.java:7828), the key of the batch `noteOperationsInBatch` receives:
/// `int op`, `int uid`, `String packageName`, `String attributionTag`, `int virtualDeviceId`, `String message`,
/// `boolean shouldCollectAsyncNotedOp`, `boolean shouldCollectMessage`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NotedOp {
    pub op: i32,
    pub uid: i32,
    pub package_name: Option<String>,
    pub attribution_tag: Option<String>,
    pub virtual_device_id: i32,
    pub message: Option<String>,
    pub should_collect_async_noted_op: bool,
    pub should_collect_message: bool,
}

impl Parcelable for NotedOp {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.op);
        p.write_i32(self.uid);
        p.write_string16(self.package_name.as_deref());
        p.write_string16(self.attribution_tag.as_deref());
        p.write_i32(self.virtual_device_id);
        p.write_string16(self.message.as_deref());
        p.write_bool(self.should_collect_async_noted_op);
        p.write_bool(self.should_collect_message);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(NotedOp {
            op: p.read_i32()?,
            uid: p.read_i32()?,
            package_name: p.read_string16()?,
            attribution_tag: p.read_string16()?,
            virtual_device_id: p.read_i32()?,
            message: p.read_string16()?,
            should_collect_async_noted_op: p.read_bool()?,
            should_collect_message: p.read_bool()?,
        })
    }
}
impl NamedParcelable for NotedOp {
    const CLASS_NAME: &'static str = "android.app.AppOpsManager$NotedOp";
}

/// The `Map<NotedOp, Integer>` of `IAppOpsService.noteOperationsInBatch(in Map)` (AppOpsManager.java:9862): a raw `Map` is
/// `Parcel.writeMap`: `int N` then per entry `writeValue(key)` (`VAL_PARCELABLE`, length-prefixed, class name + `NotedOp`)
/// and `writeValue(count)` (`VAL_INTEGER` (1) + int).
pub fn write_noted_ops_batch(p: &mut Parcel, batch: &[(NotedOp, i32)]) {
    p.write_i32(batch.len() as i32);
    for (op, n) in batch {
        write_value_parcelable(p, NotedOp::CLASS_NAME, |p| op.write_to_parcel(p));
        p.write_i32(1);
        p.write_i32(*n);
    }
}

/// `readHashMap` of the same (null = -1 reads as empty).
pub fn read_noted_ops_batch(p: &mut Parcel) -> PResult<Vec<(NotedOp, i32)>> {
    let n = p.read_i32()?;
    let n = if n < 0 { 0 } else { count(p, n, 12)? };
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let k = read_value_parcelable(p, NotedOp::CLASS_NAME, NotedOp::read_from_parcel)?;
        if p.read_i32()? != 1 {
            return Err(BAD_TYPE); // a value that is not VAL_INTEGER
        }
        out.push((k, p.read_i32()?));
    }
    Ok(out)
}
