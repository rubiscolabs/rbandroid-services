//! `Notification.extras` (and any `Bundle` we only need to read): a lossless [`Region`] of the bundle's wire
//! form plus an index of its entries, so that
//!
//! * a bundle holding binders, file descriptors (an `Icon` with an ashmem `Bitmap`, a `MediaSession.Token`) or
//!   styled text is carried and written back **byte for byte** (`rbabi-intent`'s `Bundle` refuses those),
//! * typed getters decode single values on demand ([`Extras::get_string`], [`Extras::get_char_sequence`],
//!   [`Extras::get_bundle_array`], ...), and
//! * entries can be removed or replaced ([`Extras::without_keys`], [`ExtrasBuilder`]) which re-emits the other
//!   entries' bytes unchanged.
//!
//! Wire (BaseBundle.java:1853 `writeToParcelInner`, Parcel.java:1488 `writeArrayMapInternal`):
//! `int32 length (body bytes, magic excluded)`, `int32 magic ('BNDL'|'BNDN')`, body = `int32 N` + N x
//! (`String16 key`, `writeValue`), then `int32 mHasIntent`; an empty bundle is the single word `0`; null is `-1`.
//! Entries are in `ArrayMap` order (ascending `String.hashCode()` of the key), which the builder reproduces.
//! `Parcel.writeValue` tags and which are length prefixed: Parcel.java:318-351, `isLengthPrefixed` :5153.

use rbabi_intent::java_string_hash;
use rbbinder::Parcel;
use rbbinder::status::*;

use crate::region::Region;
use crate::text::{CharSeq, read_char_sequence_array};
use crate::util::*;

pub const BUNDLE_MAGIC: i32 = 0x4C44_4E42;
pub const BUNDLE_MAGIC_NATIVE: i32 = 0x4C44_4E44;

// Parcel.VAL_* (Parcel.java:318-351)
pub const VAL_NULL: i32 = -1;
pub const VAL_STRING: i32 = 0;
pub const VAL_INTEGER: i32 = 1;
pub const VAL_MAP: i32 = 2;
pub const VAL_BUNDLE: i32 = 3;
pub const VAL_PARCELABLE: i32 = 4;
pub const VAL_SHORT: i32 = 5;
pub const VAL_LONG: i32 = 6;
pub const VAL_FLOAT: i32 = 7;
pub const VAL_DOUBLE: i32 = 8;
pub const VAL_BOOLEAN: i32 = 9;
pub const VAL_CHARSEQUENCE: i32 = 10;
pub const VAL_LIST: i32 = 11;
pub const VAL_SPARSEARRAY: i32 = 12;
pub const VAL_BYTEARRAY: i32 = 13;
pub const VAL_STRINGARRAY: i32 = 14;
pub const VAL_IBINDER: i32 = 15;
pub const VAL_PARCELABLEARRAY: i32 = 16;
pub const VAL_OBJECTARRAY: i32 = 17;
pub const VAL_INTARRAY: i32 = 18;
pub const VAL_LONGARRAY: i32 = 19;
pub const VAL_BYTE: i32 = 20;
pub const VAL_SERIALIZABLE: i32 = 21;
pub const VAL_SPARSEBOOLEANARRAY: i32 = 22;
pub const VAL_BOOLEANARRAY: i32 = 23;
pub const VAL_CHARSEQUENCEARRAY: i32 = 24;
pub const VAL_PERSISTABLEBUNDLE: i32 = 25;
pub const VAL_SIZE: i32 = 26;
pub const VAL_SIZEF: i32 = 27;
pub const VAL_DOUBLEARRAY: i32 = 28;
pub const VAL_CHAR: i32 = 29;
pub const VAL_SHORTARRAY: i32 = 30;
pub const VAL_CHARARRAY: i32 = 31;
pub const VAL_FLOATARRAY: i32 = 32;

const OBJ_SIZE: usize = 24;
const MAX_DEPTH: usize = 32;

fn is_length_prefixed(tag: i32) -> bool {
    matches!(
        tag,
        VAL_MAP | VAL_PARCELABLE | VAL_LIST | VAL_SPARSEARRAY | VAL_PARCELABLEARRAY | VAL_OBJECTARRAY | VAL_SERIALIZABLE
    )
}

/// Skips the nested `Bundle` / `PersistableBundle` at the position (the parcel is just after the tag).
fn skip_bundle(p: &mut Parcel) -> AbiResult<()> {
    let len = p.read_i32()?;
    if len <= 0 {
        return Ok(());
    }
    if len % 4 != 0 {
        return Err(AbiError::bad(format!("Bundle length is not aligned by 4: {len}")));
    }
    let magic = p.read_i32()?;
    if magic != BUNDLE_MAGIC && magic != BUNDLE_MAGIC_NATIVE {
        return Err(AbiError::bad(format!("Bad magic number for Bundle: 0x{magic:x}")));
    }
    let end = p.data_position().checked_add(len as usize + 4).ok_or_else(|| AbiError::bad("bundle length overflow"))?;
    if end > p.data_size() {
        return Err(AbiError::from(NOT_ENOUGH_DATA));
    }
    p.set_data_position(end)?;
    Ok(())
}

fn skip_bytes(p: &mut Parcel, n: usize) -> AbiResult<()> {
    let end = p.data_position().checked_add(n).ok_or_else(|| AbiError::bad("length overflow"))?;
    if end > p.data_size() {
        return Err(AbiError::from(NOT_ENOUGH_DATA));
    }
    p.set_data_position(end)?;
    Ok(())
}

/// `Parcelable[]` / list element classes whose extent can be found without a length (an element of a
/// `VAL_PARCELABLEARRAY` has none): the class name, then the data.
fn skip_parcelable_record(p: &mut Parcel) -> AbiResult<()> {
    let Some(name) = p.read_string16()? else { return Ok(()) };
    match name.as_str() {
        "android.os.Bundle" | "android.os.PersistableBundle" => skip_bundle(p),
        "android.net.Uri$StringUri" | "android.net.Uri$OpaqueUri" | "android.net.Uri$HierarchicalUri" => {
            rbbinder::Parcelable::read_from_parcel(p).map(|_: rbabi_intent::Uri| ()).map_err(status_to_abi)
        }
        "android.content.ComponentName" => {
            p.read_string16()?;
            p.read_string16()?;
            Ok(())
        }
        "android.app.PendingIntent" => {
            skip_bytes(p, OBJ_SIZE + 4)
        }
        "android.graphics.drawable.Icon" => crate::icon::Icon::read(p).map(|_| ()),
        "android.graphics.Bitmap" => crate::bitmap::Bitmap::read(p).map(|_| ()),
        "android.app.Person" => crate::person::Person::read(p).map(|_| ()),
        "android.app.Notification$Action" => crate::notification::Action::read(p).map(|_| ()),
        "android.app.RemoteInput" => crate::notification::RemoteInput::read(p).map(|_| ()),
        other => Err(AbiError::unsupported(format!(
            "Parcelable[] element of class {other}: elements carry no length, so an unknown class cannot be skipped"
        ))),
    }
}

/// Skips one `writeValue` body of type `tag` (the tag and, for length-prefixed types, the length word were
/// already read; `end` is then the end of the region).
fn skip_value_body(p: &mut Parcel, tag: i32, end: Option<usize>, depth: usize) -> AbiResult<()> {
    if depth > MAX_DEPTH {
        return Err(AbiError::bad("value nesting too deep"));
    }
    let arr = |p: &mut Parcel, elem: usize| -> AbiResult<()> {
        let n = p.read_i32()?;
        if n < 0 {
            return Ok(());
        }
        let n = check_count(p, n, elem)?;
        skip_bytes(p, n * elem)
    };
    match tag {
        VAL_NULL => {}
        VAL_STRING => {
            p.read_string16()?;
        }
        VAL_INTEGER | VAL_SHORT | VAL_FLOAT | VAL_BOOLEAN | VAL_BYTE | VAL_CHAR => skip_bytes(p, 4)?,
        VAL_LONG | VAL_DOUBLE | VAL_SIZE | VAL_SIZEF => skip_bytes(p, 8)?,
        VAL_BUNDLE | VAL_PERSISTABLEBUNDLE => skip_bundle(p)?,
        VAL_CHARSEQUENCE => {
            CharSeq::read(p)?;
        }
        VAL_BYTEARRAY => {
            let n = p.read_i32()?;
            if n > 0 {
                skip_bytes(p, pad4(n as usize))?;
            }
        }
        VAL_STRINGARRAY => {
            p.read_string_array()?;
        }
        VAL_IBINDER => skip_bytes(p, OBJ_SIZE + 4)?,
        VAL_INTARRAY | VAL_BOOLEANARRAY | VAL_SHORTARRAY | VAL_CHARARRAY | VAL_FLOATARRAY => arr(p, 4)?,
        VAL_LONGARRAY | VAL_DOUBLEARRAY => arr(p, 8)?,
        VAL_SPARSEBOOLEANARRAY => arr(p, 8)?,
        VAL_CHARSEQUENCEARRAY => {
            read_char_sequence_array(p)?;
        }
        // length prefixed: jump to the end
        VAL_MAP | VAL_PARCELABLE | VAL_LIST | VAL_SPARSEARRAY | VAL_OBJECTARRAY | VAL_SERIALIZABLE => {
            let end = end.ok_or_else(|| AbiError::bad("length prefixed value without a length"))?;
            p.set_data_position(end)?;
        }
        VAL_PARCELABLEARRAY => {
            // length prefixed as a whole too (isLengthPrefixed), but the elements carry class names
            let end = end.ok_or_else(|| AbiError::bad("length prefixed value without a length"))?;
            p.set_data_position(end)?;
        }
        other => return Err(AbiError::bad(format!("Unmarshalling unknown type code {other} at offset {}", p.data_position().saturating_sub(4)))),
    }
    Ok(())
}

/// Skips a whole `writeValue` (tag [, length], body). Returns the tag.
pub fn skip_value(p: &mut Parcel) -> AbiResult<i32> {
    let tag = p.read_i32()?;
    if is_length_prefixed(tag) {
        let len = p.read_i32()?;
        let start = p.data_position();
        if len < 0 || start.saturating_add(len as usize) > p.data_size() {
            return Err(AbiError::bad(format!("bad length {len} for value type {tag}")));
        }
        skip_value_body(p, tag, Some(start + len as usize), 0)?;
    } else {
        skip_value_body(p, tag, None, 0)?;
    }
    Ok(tag)
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    key: String,
    tag: i32,
    /// Offsets in the region of the key's first byte, the value's tag word, and the value's end.
    key_start: usize,
    start: usize,
    end: usize,
}

/// A parsed-on-demand `Bundle`.
#[derive(Debug, Clone, PartialEq)]
pub struct Extras {
    region: Region,
    entries: Vec<Entry>,
    has_intent: bool,
}

impl Extras {
    /// An empty bundle (wire form: the single word 0).
    pub fn empty() -> Extras {
        Extras { region: Region::from_bytes(vec![0, 0, 0, 0]), entries: vec![], has_intent: false }
    }

    /// `Parcel.readBundle()`: `None` for the null marker (-1).
    pub fn read(p: &mut Parcel) -> AbiResult<Option<Extras>> {
        let start = p.data_position();
        let len = p.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        if len == 0 {
            return Ok(Some(Extras::empty()));
        }
        if len % 4 != 0 {
            return Err(AbiError::bad(format!("Bundle length is not aligned by 4: {len}")));
        }
        let magic = p.read_i32()?;
        if magic != BUNDLE_MAGIC && magic != BUNDLE_MAGIC_NATIVE {
            return Err(AbiError::bad(format!("Bad magic number for Bundle: 0x{magic:x}")));
        }
        let body = p.data_position();
        let body_end = body.checked_add(len as usize).ok_or_else(|| AbiError::bad("bundle length overflow"))?;
        if body_end + 4 > p.data_size() {
            return Err(AbiError::from(NOT_ENOUGH_DATA));
        }
        let n = p.read_i32()?;
        let n = check_count(p, n, 8)?;
        let mut entries: Vec<Entry> = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            let key_start = p.data_position() - start;
            let key = p.read_string16()?.ok_or_else(|| AbiError::bad("null key in a Bundle"))?;
            let vstart = p.data_position() - start;
            let tag = skip_value(p)?;
            let vend = p.data_position() - start;
            if entries.iter().any(|e| e.key == key) {
                return Err(AbiError::bad(format!("Duplicate key in ArrayMap: {key}")));
            }
            entries.push(Entry { key, tag, key_start, start: vstart, end: vend });
        }
        if p.data_position() != body_end {
            return Err(AbiError::bad("bundle body does not match its length"));
        }
        let has_intent = p.read_i32()? != 0;
        let region = Region::capture_to_here(p, start)?;
        Ok(Some(Extras { region, entries, has_intent }))
    }

    /// `Parcel.writeBundle`: null is -1.
    pub fn write(b: Option<&Extras>, p: &mut Parcel) -> AbiResult<()> {
        match b {
            None => {
                p.write_i32(-1);
                Ok(())
            }
            Some(b) => b.region.write(p),
        }
    }

    pub fn wire_len(&self) -> usize {
        self.region.len()
    }
    pub fn region(&self) -> &Region {
        &self.region
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn has_intent(&self) -> bool {
        self.has_intent
    }
    pub fn keys(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.key.as_str()).collect()
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.entry(key).is_some()
    }
    /// The `Parcel.VAL_*` tag of the value under `key`.
    pub fn value_type(&self, key: &str) -> Option<i32> {
        self.entry(key).map(|e| e.tag)
    }

    fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// The bytes of the value (tag word included) as a carried region.
    pub fn get_raw(&self, key: &str) -> Option<(i32, Region)> {
        let e = self.entry(key)?;
        let mut p = Parcel::new();
        self.region.write_range(&mut p, e.start, e.end).ok()?;
        let len = p.data_size();
        Region::capture(&p, 0, len).ok().map(|r| (e.tag, r))
    }

    /// A parcel over the value's bytes, positioned after the tag (and the length word).
    /// Values holding binders/fds are not readable this way (use [`Extras::get_raw`]).
    fn value_reader(&self, key: &str, want: &[i32]) -> Option<(Parcel, i32)> {
        let e = self.entry(key)?;
        if !want.is_empty() && !want.contains(&e.tag) {
            return None;
        }
        let bytes = self.region.bytes()[e.start..e.end].to_vec();
        let mut p = Parcel::from_bytes(bytes);
        let tag = p.read_i32().ok()?;
        if is_length_prefixed(tag) {
            p.read_i32().ok()?;
        }
        Some((p, tag))
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        let (mut p, _) = self.value_reader(key, &[VAL_STRING])?;
        p.read_string16().ok().flatten()
    }

    /// `Bundle.getCharSequence`: a `String` or a (possibly styled) `CharSequence`.
    pub fn get_char_sequence(&self, key: &str) -> Option<CharSeq> {
        let (mut p, tag) = self.value_reader(key, &[VAL_STRING, VAL_CHARSEQUENCE])?;
        if tag == VAL_STRING {
            return p.read_string16().ok().flatten().map(CharSeq::Plain);
        }
        CharSeq::read(&mut p).ok().flatten()
    }
    /// `getCharSequence(key).toString()`.
    pub fn get_text(&self, key: &str) -> Option<String> {
        self.get_char_sequence(key).map(|c| c.to_plain_string())
    }

    pub fn get_int_opt(&self, key: &str) -> Option<i32> {
        let (mut p, _) = self.value_reader(key, &[VAL_INTEGER])?;
        p.read_i32().ok()
    }
    pub fn get_int(&self, key: &str) -> i32 {
        self.get_int_opt(key).unwrap_or(0)
    }
    pub fn get_long_opt(&self, key: &str) -> Option<i64> {
        let (mut p, _) = self.value_reader(key, &[VAL_LONG])?;
        p.read_i64().ok()
    }
    pub fn get_long(&self, key: &str) -> i64 {
        self.get_long_opt(key).unwrap_or(0)
    }
    /// `readValue` of `VAL_BOOLEAN` is `readInt() == 1`.
    pub fn get_bool_opt(&self, key: &str) -> Option<bool> {
        let (mut p, _) = self.value_reader(key, &[VAL_BOOLEAN])?;
        p.read_i32().ok().map(|v| v == 1)
    }
    pub fn get_bool(&self, key: &str) -> bool {
        self.get_bool_opt(key).unwrap_or(false)
    }
    pub fn get_float(&self, key: &str) -> f32 {
        self.value_reader(key, &[VAL_FLOAT]).and_then(|(mut p, _)| p.read_f32().ok()).unwrap_or(0.0)
    }
    pub fn get_string_array(&self, key: &str) -> Option<Vec<Option<String>>> {
        let (mut p, _) = self.value_reader(key, &[VAL_STRINGARRAY])?;
        p.read_string_array().ok().flatten()
    }
    pub fn get_int_array(&self, key: &str) -> Option<Vec<i32>> {
        let (mut p, _) = self.value_reader(key, &[VAL_INTARRAY])?;
        p.read_i32_array().ok().flatten()
    }
    pub fn get_char_sequence_array(&self, key: &str) -> Option<Vec<Option<CharSeq>>> {
        let (mut p, _) = self.value_reader(key, &[VAL_CHARSEQUENCEARRAY])?;
        read_char_sequence_array(&mut p).ok().flatten()
    }
    /// A nested `Bundle`.
    pub fn get_bundle(&self, key: &str) -> Option<Extras> {
        let e = self.entry(key)?;
        if e.tag != VAL_BUNDLE {
            return None;
        }
        // the nested bundle may hold binders/fds: read it from a region copy, keeping objects
        let (_, raw) = self.get_raw(key)?;
        let mut p = raw.reader().ok()?;
        p.read_i32().ok()?; // tag
        Extras::read(&mut p).ok().flatten()
    }

    /// A `Parcelable` value: its class name and the data after the name (as a carried region).
    pub fn get_parcelable(&self, key: &str) -> Option<(String, Region)> {
        let e = self.entry(key)?;
        if e.tag != VAL_PARCELABLE {
            return None;
        }
        let (_, raw) = self.get_raw(key)?;
        parcelable_value_of(&raw)
    }

    /// An `ArrayList` / list of values (`VAL_LIST`): each element as (tag, carried region with the tag).
    pub fn get_list_elements(&self, key: &str) -> Option<Vec<(i32, Region)>> {
        let e = self.entry(key)?;
        if e.tag != VAL_LIST {
            return None;
        }
        let (_, raw) = self.get_raw(key)?;
        list_elements(&raw)
    }

    /// An `ArrayList<Parcelable>` (or `putParcelableArrayList`): each element's class name and data.
    pub fn get_parcelable_list(&self, key: &str) -> Option<Vec<(String, Region)>> {
        let els = self.get_list_elements(key)?;
        els.into_iter().filter(|(t, _)| *t == VAL_PARCELABLE).map(|(_, r)| parcelable_value_of(&r)).collect()
    }

    /// A `Parcelable[]` of `Bundle`s (`MessagingStyle` messages): each element decoded as a bundle.
    pub fn get_bundle_array(&self, key: &str) -> Option<Vec<Extras>> {
        let e = self.entry(key)?;
        if e.tag != VAL_PARCELABLEARRAY {
            return None;
        }
        let (_, raw) = self.get_raw(key)?;
        let mut p = raw.reader().ok()?;
        p.read_i32().ok()?; // tag
        p.read_i32().ok()?; // length
        let n = p.read_i32().ok()?;
        if n < 0 {
            return Some(vec![]);
        }
        let mut out = vec![];
        for _ in 0..n {
            let name = p.read_string16().ok()??;
            if name != "android.os.Bundle" {
                return None;
            }
            out.push(Extras::read(&mut p).ok()??);
        }
        Some(out)
    }

    /// Parcelable (class name, data region) elements of a `Parcelable[]` for the classes this crate knows.
    pub fn get_parcelable_array(&self, key: &str) -> Option<Vec<(String, Region)>> {
        let e = self.entry(key)?;
        if e.tag != VAL_PARCELABLEARRAY {
            return None;
        }
        let (_, raw) = self.get_raw(key)?;
        let mut p = raw.reader().ok()?;
        p.read_i32().ok()?;
        p.read_i32().ok()?;
        let n = p.read_i32().ok()?;
        let mut out = vec![];
        for _ in 0..n.max(0) {
            let rec_start = p.data_position();
            let name_pos = p.data_position();
            let name = p.read_string16().ok()??;
            let data_start = p.data_position();
            p.set_data_position(name_pos).ok()?;
            skip_parcelable_record(&mut p).ok()?;
            out.push((name, Region::capture(&p, data_start, p.data_position()).ok()?));
            let _ = rec_start;
        }
        Some(out)
    }

    /// A copy without the entries under these keys (every other entry's bytes are kept as they were).
    pub fn without_keys(&self, keys: &[&str]) -> AbiResult<Extras> {
        if !self.entries.iter().any(|e| keys.contains(&e.key.as_str())) {
            return Ok(self.clone());
        }
        let keep: Vec<&Entry> = self.entries.iter().filter(|e| !keys.contains(&e.key.as_str())).collect();
        self.rebuild(keep.iter().map(|e| Piece::Kept(e)).collect())
    }

    fn rebuild(&self, pieces: Vec<Piece<'_>>) -> AbiResult<Extras> {
        if pieces.is_empty() {
            return Ok(Extras::empty());
        }
        let mut p = Parcel::new();
        p.write_i32(-1); // length, patched
        p.write_i32(BUNDLE_MAGIC);
        let body = p.data_position();
        p.write_i32(pieces.len() as i32);
        for piece in pieces {
            match piece {
                Piece::Kept(e) => self.region.write_range(&mut p, e.key_start, e.end)?,
                Piece::New { key, value } => {
                    p.write_string16(Some(key));
                    value.write(&mut p)?;
                }
            }
        }
        let end = p.data_position();
        p.set_data_position(0)?;
        p.write_i32((end - body) as i32);
        p.set_data_position(end)?;
        p.write_i32(self.has_intent as i32);
        p.rewind();
        let ex = Extras::read(&mut p)?.ok_or_else(|| AbiError::bad("rebuilt bundle read back as null"))?;
        Ok(ex)
    }

    /// A copy with `key` set to `value` (a region that starts with its `writeValue` tag), at its `ArrayMap` position.
    pub fn with_value(&self, key: &str, value: Region) -> AbiResult<Extras> {
        let mut items: Vec<(String, Option<&Entry>, Option<Region>)> = Vec::new();
        for e in &self.entries {
            if e.key == key {
                continue;
            }
            items.push((e.key.clone(), Some(e), None));
        }
        items.push((key.to_string(), None, Some(value)));
        items.sort_by_key(|(k, _, _)| java_string_hash(k));
        let pieces = items
            .iter()
            .map(|(k, e, v)| match (e, v) {
                (Some(e), _) => Piece::Kept(e),
                (None, Some(v)) => Piece::New { key: k, value: v },
                _ => unreachable!(),
            })
            .collect();
        self.rebuild(pieces)
    }

    pub fn with_int(&self, key: &str, v: i32) -> AbiResult<Extras> {
        let mut p = Parcel::new();
        p.write_i32(VAL_INTEGER);
        p.write_i32(v);
        let len = p.data_size();
        self.with_value(key, Region::capture(&p, 0, len)?)
    }
    pub fn with_string(&self, key: &str, v: &str) -> AbiResult<Extras> {
        let mut p = Parcel::new();
        p.write_i32(VAL_STRING);
        p.write_string16(Some(v));
        let len = p.data_size();
        self.with_value(key, Region::capture(&p, 0, len)?)
    }
    pub fn with_bool(&self, key: &str, v: bool) -> AbiResult<Extras> {
        let mut p = Parcel::new();
        p.write_i32(VAL_BOOLEAN);
        p.write_i32(v as i32);
        let len = p.data_size();
        self.with_value(key, Region::capture(&p, 0, len)?)
    }
}

enum Piece<'a> {
    Kept(&'a Entry),
    New { key: &'a str, value: &'a Region },
}

fn parcelable_value_of(raw: &Region) -> Option<(String, Region)> {
    let mut p = raw.reader().ok()?;
    p.read_i32().ok()?; // VAL_PARCELABLE
    let len = p.read_i32().ok()?;
    let start = p.data_position();
    let name = p.read_string16().ok()??;
    let data_start = p.data_position();
    let end = start + len as usize;
    Some((name, Region::capture(&p, data_start, end).ok()?))
}

fn list_elements(raw: &Region) -> Option<Vec<(i32, Region)>> {
    let mut p = raw.reader().ok()?;
    p.read_i32().ok()?; // VAL_LIST
    p.read_i32().ok()?; // length
    let n = p.read_i32().ok()?;
    let mut out = vec![];
    for _ in 0..n.max(0) {
        let s = p.data_position();
        let tag = skip_value(&mut p).ok()?;
        out.push((tag, Region::capture(&p, s, p.data_position()).ok()?));
    }
    Some(out)
}

/// Builds an [`Extras`] entry by entry (tests, and the adapter when it must add an extra).
#[derive(Default)]
pub struct ExtrasBuilder {
    items: Vec<(String, Region)>,
    has_intent: bool,
}

impl ExtrasBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn put_with(mut self, key: &str, f: impl FnOnce(&mut Parcel)) -> Self {
        let mut p = Parcel::new();
        f(&mut p);
        let len = p.data_size();
        let r = Region::capture(&p, 0, len).expect("capturing a freshly built value");
        self.items.retain(|(k, _)| k != key);
        self.items.push((key.to_string(), r));
        self
    }

    pub fn string(self, key: &str, v: &str) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_STRING);
            p.write_string16(Some(v));
        })
    }
    pub fn char_sequence(self, key: &str, v: &CharSeq) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_CHARSEQUENCE);
            CharSeq::write(Some(v), p);
        })
    }
    pub fn int(self, key: &str, v: i32) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_INTEGER);
            p.write_i32(v);
        })
    }
    pub fn long(self, key: &str, v: i64) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_LONG);
            p.write_i64(v);
        })
    }
    pub fn boolean(self, key: &str, v: bool) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_BOOLEAN);
            p.write_i32(v as i32);
        })
    }
    pub fn float(self, key: &str, v: f32) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_FLOAT);
            p.write_f32(v);
        })
    }
    pub fn string_array(self, key: &str, v: &[&str]) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_STRINGARRAY);
            let v: Vec<Option<String>> = v.iter().map(|s| Some(s.to_string())).collect();
            p.write_string_array(Some(&v));
        })
    }
    pub fn int_array(self, key: &str, v: &[i32]) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_INTARRAY);
            p.write_i32_array(Some(v));
        })
    }
    pub fn char_sequence_array(self, key: &str, v: &[Option<CharSeq>]) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_CHARSEQUENCEARRAY);
            crate::text::write_char_sequence_array(p, Some(v));
        })
    }
    pub fn bundle(self, key: &str, v: &Extras) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_BUNDLE);
            v.region.write(p).expect("writing a nested bundle");
        })
    }
    /// A `Parcelable` value: class name + data written by `body`.
    pub fn parcelable(self, key: &str, class_name: &str, body: impl FnOnce(&mut Parcel)) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_PARCELABLE);
            let lp = p.data_position();
            p.write_i32(-1);
            let s = p.data_position();
            p.write_string16(Some(class_name));
            body(p);
            let e = p.data_position();
            p.set_data_position(lp).unwrap();
            p.write_i32((e - s) as i32);
            p.set_data_position(e).unwrap();
        })
    }
    /// `putParcelableArray` of bundles.
    pub fn bundle_array(self, key: &str, v: &[Extras]) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_PARCELABLEARRAY);
            let lp = p.data_position();
            p.write_i32(-1);
            let s = p.data_position();
            p.write_i32(v.len() as i32);
            for b in v {
                p.write_string16(Some("android.os.Bundle"));
                b.region.write(p).expect("writing a nested bundle");
            }
            let e = p.data_position();
            p.set_data_position(lp).unwrap();
            p.write_i32((e - s) as i32);
            p.set_data_position(e).unwrap();
        })
    }
    /// `putParcelableArrayList` / any `ArrayList` of values: elements are written by `body` as `writeValue`s.
    pub fn list(self, key: &str, count: usize, body: impl FnOnce(&mut Parcel)) -> Self {
        self.put_with(key, |p| {
            p.write_i32(VAL_LIST);
            let lp = p.data_position();
            p.write_i32(-1);
            let s = p.data_position();
            p.write_i32(count as i32);
            body(p);
            let e = p.data_position();
            p.set_data_position(lp).unwrap();
            p.write_i32((e - s) as i32);
            p.set_data_position(e).unwrap();
        })
    }
    pub fn null(self, key: &str) -> Self {
        self.put_with(key, |p| p.write_i32(VAL_NULL))
    }
    pub fn raw_value(mut self, key: &str, value: Region) -> Self {
        self.items.retain(|(k, _)| k != key);
        self.items.push((key.to_string(), value));
        self
    }
    pub fn has_intent(mut self, v: bool) -> Self {
        self.has_intent = v;
        self
    }

    pub fn build(self) -> Extras {
        if self.items.is_empty() {
            return Extras::empty();
        }
        let mut items = self.items;
        items.sort_by_key(|(k, _)| java_string_hash(k)); // stable: ArrayMap order
        let mut p = Parcel::new();
        p.write_i32(-1);
        p.write_i32(BUNDLE_MAGIC);
        let body = p.data_position();
        p.write_i32(items.len() as i32);
        for (k, v) in &items {
            p.write_string16(Some(k));
            v.write(&mut p).expect("writing a value");
        }
        let end = p.data_position();
        p.set_data_position(0).unwrap();
        p.write_i32((end - body) as i32);
        p.set_data_position(end).unwrap();
        p.write_i32(self.has_intent as i32);
        p.rewind();
        Extras::read(&mut p).expect("built bundle parses").expect("not null")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_null() {
        let mut p = Parcel::new();
        Extras::write(Some(&Extras::empty()), &mut p).unwrap();
        Extras::write(None, &mut p).unwrap();
        assert_eq!(p.data(), &[0, 0, 0, 0, 255, 255, 255, 255]);
        p.rewind();
        assert!(Extras::read(&mut p).unwrap().unwrap().is_empty());
        assert!(Extras::read(&mut p).unwrap().is_none());
    }

    #[test]
    fn matches_rbabi_intent_bundle_bytes() {
        // the same content written by rbabi-intent's Bundle (derived from BaseBundle.java) and by the builder
        let mut b = rbabi_intent::Bundle::new();
        b.put_string("android.title", "Hello");
        b.put_int("android.progress", 5);
        b.put_bool("android.showWhen", true);
        b.put_long("t", 1234567890123);
        let mut want = Parcel::new();
        rbbinder::Parcelable::write_to_parcel(&b, &mut want);
        let e = ExtrasBuilder::new()
            .string("android.title", "Hello")
            .int("android.progress", 5)
            .boolean("android.showWhen", true)
            .long("t", 1234567890123)
            .build();
        let mut got = Parcel::new();
        Extras::write(Some(&e), &mut got).unwrap();
        assert_eq!(got.data(), want.data());
        assert_eq!(e.get_string("android.title").as_deref(), Some("Hello"));
        assert_eq!(e.get_int("android.progress"), 5);
        assert!(e.get_bool("android.showWhen"));
        assert_eq!(e.get_long("t"), 1234567890123);
        // read -> write is the identity
        let mut p = Parcel::from_bytes(got.data().to_vec());
        let r = Extras::read(&mut p).unwrap().unwrap();
        let mut again = Parcel::new();
        Extras::write(Some(&r), &mut again).unwrap();
        assert_eq!(again.data(), got.data());
    }

    #[test]
    fn styled_title_and_nested_values() {
        let styled = CharSeq::Styled {
            text: "Bold".into(),
            spans: vec![crate::text::Span { kind: 7, body: vec![1, 0, 0, 0, 0, 0, 0, 0], start: 0, end: 4, flags: 33 }],
        };
        let msg = ExtrasBuilder::new().char_sequence("text", &"hi".into()).long("time", 42).build();
        let e = ExtrasBuilder::new()
            .char_sequence("android.title", &styled)
            .char_sequence_array("android.textLines", &[Some("a".into()), Some("b".into())])
            .bundle_array("android.messages", &[msg.clone(), msg])
            .int_array("android.compactActions", &[0, 2])
            .build();
        assert_eq!(e.get_char_sequence("android.title"), Some(styled));
        assert_eq!(e.get_text("android.title").as_deref(), Some("Bold"));
        assert_eq!(e.get_char_sequence_array("android.textLines").unwrap().len(), 2);
        let msgs = e.get_bundle_array("android.messages").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].get_text("text").as_deref(), Some("hi"));
        assert_eq!(msgs[1].get_long("time"), 42);
        assert_eq!(e.get_int_array("android.compactActions").unwrap(), vec![0, 2]);
        // lossless
        let mut p = Parcel::new();
        Extras::write(Some(&e), &mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = Extras::read(&mut p).unwrap().unwrap();
        let mut q = Parcel::new();
        Extras::write(Some(&r), &mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
    }

    #[test]
    fn without_keys_and_with_value_keep_other_bytes() {
        let e = ExtrasBuilder::new().string("a", "x").int("b", 1).string("android.substName", "Fake").build();
        let r = e.without_keys(&["android.substName"]).unwrap();
        assert!(!r.contains_key("android.substName"));
        assert_eq!(r.get_string("a").as_deref(), Some("x"));
        let want = ExtrasBuilder::new().string("a", "x").int("b", 1).build();
        let (mut p1, mut p2) = (Parcel::new(), Parcel::new());
        Extras::write(Some(&r), &mut p1).unwrap();
        Extras::write(Some(&want), &mut p2).unwrap();
        assert_eq!(p1.data(), p2.data());
        let all = r.without_keys(&["a", "b"]).unwrap();
        assert!(all.is_empty());
        let added = r.with_int("c", 9).unwrap();
        assert_eq!(added.get_int("c"), 9);
        assert_eq!(added.get_string("a").as_deref(), Some("x"));
        let want2 = ExtrasBuilder::new().string("a", "x").int("b", 1).int("c", 9).build();
        let mut p3 = Parcel::new();
        Extras::write(Some(&added), &mut p3).unwrap();
        let mut p4 = Parcel::new();
        Extras::write(Some(&want2), &mut p4).unwrap();
        assert_eq!(p3.data(), p4.data());
    }

    #[test]
    fn parcelable_values_are_carried() {
        let e = ExtrasBuilder::new()
            .parcelable("android.mediaSession", "android.media.session.MediaSession$Token", |p| {
                p.write_i32(10042);
            })
            .build();
        let (cls, data) = e.get_parcelable("android.mediaSession").unwrap();
        assert_eq!(cls, "android.media.session.MediaSession$Token");
        assert_eq!(data.bytes(), &[0x3a, 0x27, 0, 0]);
    }

    #[test]
    fn rejects_garbage() {
        let mut p = Parcel::from_bytes(vec![8, 0, 0, 0, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(Extras::read(&mut p).is_err());
        // unknown value tag
        let mut p = Parcel::new();
        p.write_i32(-1);
        p.write_i32(BUNDLE_MAGIC);
        p.write_i32(1);
        p.write_string16(Some("k"));
        p.write_i32(99);
        p.write_i32(0);
        p.set_data_position(0).unwrap();
        p.write_i32(12);
        p.rewind();
        assert!(Extras::read(&mut p).unwrap_err().message.contains("unknown type code 99"));
    }
}
