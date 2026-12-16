//! `android.content.AttributionSourceState` (the AIDL structured parcelable) and `android.content.AttributionSource`
//! (the Java class wrapping it).
//!
//! `AttributionSourceState.aidl` is not in the sparse checkout; it was fetched from
//! `frameworks/native/libs/permission/aidl/android/content/AttributionSourceState.aidl` (android16-qpr2-release):
//!
//! ```text
//! parcelable AttributionSourceState {
//!     int pid = -1;  int uid = -1;  int deviceId = 0;
//!     @nullable @utf8InCpp String packageName;  @nullable @utf8InCpp String attributionTag;
//!     @nullable IBinder token;  @nullable @utf8InCpp String[] renouncedPermissions;
//!     AttributionSourceState[] next;   // an array "as a workaround", C++ cannot nest the parcelable
//! }
//! ```
//!
//! Wire (AIDL Java backend, docs/AIDL.md): `int32 size` (counted from the size word itself), then `pid`, `uid`, `deviceId`
//! (int32), `writeString(packageName)`, `writeString(attributionTag)` (**String16**: `@utf8InCpp` only changes the C++
//! backend), `writeStrongBinder(token)`, `writeStringArray(renouncedPermissions)` (int N or -1, N x String16),
//! `writeTypedArray(next)` (int N or -1, each `int32 1` + a nested structured parcelable). A reader stops at the size.
//!
//! `AttributionSource.writeToParcel` is `mAttributionSourceState.writeToParcel` (AttributionSource.java:621): the
//! same bytes. Where an AIDL signature says `in AttributionSource` the Java stub reads a typed object (`int32 1` + those
//! bytes) and then **verifies the caller** (AttributionSource.java:188-209: [`AttributionSource::enforce_unparceled`]).

use rbbinder::status::{BAD_VALUE};
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::wire::*;

/// The AIDL parcelable. `next` is `None` for the AIDL default (null) and `Some(vec![])` for what
/// `AttributionSource`'s constructors write when there is no next source (AttributionSource.java:184).
#[derive(Debug, Clone)]
pub struct AttributionSourceState {
    pub pid: i32,
    pub uid: i32,
    pub device_id: i32,
    pub package_name: Option<String>,
    pub attribution_tag: Option<String>,
    pub token: Option<SpIBinder>,
    pub renounced_permissions: Option<Vec<Option<String>>>,
    pub next: Option<Vec<AttributionSourceState>>,
}

impl Default for AttributionSourceState {
    fn default() -> Self {
        AttributionSourceState {
            pid: -1,
            uid: -1,
            device_id: 0,
            package_name: None,
            attribution_tag: None,
            token: None,
            renounced_permissions: None,
            next: None,
        }
    }
}

fn token_eq(a: &Option<SpIBinder>, b: &Option<SpIBinder>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.ptr_eq(b),
        _ => false,
    }
}

impl PartialEq for AttributionSourceState {
    fn eq(&self, o: &Self) -> bool {
        self.pid == o.pid
            && self.uid == o.uid
            && self.device_id == o.device_id
            && self.package_name == o.package_name
            && self.attribution_tag == o.attribution_tag
            && token_eq(&self.token, &o.token)
            && self.renounced_permissions == o.renounced_permissions
            && self.next == o.next
    }
}

impl AttributionSourceState {
    pub fn new(uid: i32, package: &str, tag: Option<&str>) -> Self {
        AttributionSourceState {
            uid,
            package_name: Some(package.to_string()),
            attribution_tag: tag.map(str::to_string),
            ..Default::default()
        }
    }

    /// `AttributionSource.getNext()`: the first element of `next`, if any (AttributionSource.java:getNext).
    pub fn next_source(&self) -> Option<&AttributionSourceState> {
        self.next.as_ref().and_then(|n| n.first())
    }

    /// `this` pointing at `next` (`new AttributionSource(current, next)`, AttributionSource.java:155).
    pub fn with_next(mut self, next: AttributionSourceState) -> Self {
        self.next = Some(vec![next]);
        self
    }

    /// 1 + the length of the `next` chain.
    pub fn chain_len(&self) -> usize {
        1 + self.next_source().map_or(0, |n| n.chain_len())
    }

    /// `AttributionSource.equalsExceptToken` (AttributionSource.java:601): uid, package, tag, renounced permissions and
    /// the *whole* `next` source (token included, `Objects.equals(getNext(), o.getNext())`).
    pub fn equals_except_token(&self, o: &AttributionSourceState) -> bool {
        self.uid == o.uid
            && self.package_name == o.package_name
            && self.attribution_tag == o.attribution_tag
            && self.renounced_permissions == o.renounced_permissions
            && match (self.next_source(), o.next_source()) {
                (None, None) => true,
                (Some(a), Some(b)) => a.equals_except_token(b) && token_eq(&a.token, &b.token),
                _ => false,
            }
    }
}

impl Parcelable for AttributionSourceState {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let start = p.begin_parcelable();
        p.write_i32(self.pid);
        p.write_i32(self.uid);
        p.write_i32(self.device_id);
        p.write_string16(self.package_name.as_deref());
        p.write_string16(self.attribution_tag.as_deref());
        p.write_strong_binder(self.token.as_ref());
        p.write_string_array(self.renounced_permissions.as_deref());
        match &self.next {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for e in v {
                    p.write_i32(1);
                    e.write_to_parcel(p);
                }
            }
        }
        p.end_parcelable(start);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let start = p.data_position();
        let size = p.read_i32()?;
        if size < 4 {
            return Err(BAD_VALUE); // BadParcelableException "Parcelable too small"
        }
        let end = start.checked_add(size as usize).ok_or(BAD_VALUE)?;
        if end > p.data_size() {
            return Err(BAD_VALUE);
        }
        let mut s = AttributionSourceState::default();
        let r = (|| -> PResult<()> {
            let more = |p: &Parcel| p.data_position() < end;
            if !more(p) {
                return Ok(());
            }
            s.pid = p.read_i32()?;
            if !more(p) {
                return Ok(());
            }
            s.uid = p.read_i32()?;
            if !more(p) {
                return Ok(());
            }
            s.device_id = p.read_i32()?;
            if !more(p) {
                return Ok(());
            }
            s.package_name = p.read_string16()?;
            if !more(p) {
                return Ok(());
            }
            s.attribution_tag = p.read_string16()?;
            if !more(p) {
                return Ok(());
            }
            s.token = p.read_strong_binder()?;
            if !more(p) {
                return Ok(());
            }
            s.renounced_permissions = p.read_string_array()?;
            if !more(p) {
                return Ok(());
            }
            let n = p.read_i32()?;
            if n >= 0 {
                let n = count(p, n, 4)?;
                let mut v = Vec::with_capacity(n.min(16));
                for _ in 0..n {
                    if p.read_i32()? == 0 {
                        return Err(BAD_VALUE); // a null element: createTypedArray gives null, the chain is malformed
                    }
                    v.push(AttributionSourceState::read_from_parcel(p)?);
                }
                s.next = Some(v);
            }
            Ok(())
        })();
        r?;
        p.set_data_position(end)?;
        Ok(s)
    }
}

/// `android.content.AttributionSource`: the Java class around an [`AttributionSourceState`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AttributionSource(pub AttributionSourceState);

/// `Process.SYSTEM_UID`, `Process.ROOT_UID`, `Process.INVALID_PID`, `UserHandle.PER_USER_RANGE`.
const SYSTEM_UID: i32 = 1000;
const ROOT_UID: i32 = 0;
const INVALID_PID: i32 = -1;
const PER_USER_RANGE: i32 = 100_000;

impl AttributionSource {
    pub fn new(uid: i32, pid: i32, package: Option<&str>, tag: Option<&str>, token: Option<SpIBinder>) -> Self {
        AttributionSource(AttributionSourceState {
            uid,
            pid,
            package_name: package.map(str::to_string),
            attribution_tag: tag.map(str::to_string),
            token,
            next: Some(Vec::new()),
            ..Default::default()
        })
    }

    pub fn state(&self) -> &AttributionSourceState {
        &self.0
    }

    /// `checkCallingUid` (AttributionSource.java:360): the caller is root, a system app id, or the source's own uid.
    pub fn check_calling_uid(&self, calling_uid: i32) -> bool {
        calling_uid == ROOT_UID || calling_uid % PER_USER_RANGE == SYSTEM_UID || calling_uid == self.0.uid
    }

    /// `checkCallingPid` (AttributionSource.java:397): an unset pid, or the caller's.
    pub fn check_calling_pid(&self, calling_pid: i32) -> bool {
        self.0.pid == INVALID_PID || calling_pid == self.0.pid
    }

    /// What the `AttributionSource(Parcel)` constructor does after reading the state (AttributionSource.java:188-209):
    /// `enforceCallingUid`, pid invalidated for a oneway call (`getCallingPid() == 0`), `enforceCallingPid`.
    /// The error is the `SecurityException` message.
    pub fn enforce_unparceled(&mut self, calling_uid: i32, calling_pid: i32) -> Result<(), String> {
        if !self.check_calling_uid(calling_uid) {
            return Err(format!("Calling uid: {calling_uid} doesn't match source uid: {}", self.0.uid));
        }
        if calling_pid == 0 {
            self.0.pid = INVALID_PID;
        }
        if !self.check_calling_pid(calling_pid) {
            return Err(if calling_pid == 0 {
                "Calling pid unavailable due to oneway Binder call.".to_string()
            } else {
                format!("Calling pid: {calling_pid} doesn't match source pid: {}", self.0.pid)
            });
        }
        Ok(())
    }
}

impl Parcelable for AttributionSource {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.0.write_to_parcel(p)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(AttributionSource(AttributionSourceState::read_from_parcel(p)?))
    }
}
