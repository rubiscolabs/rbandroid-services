//! `android.content.Intent`, `ClipData` and `ClipDescription`.
//!
//! Spec: frameworks/base/core/java/android/content/Intent.java (Android 16 QPR2)
//!
//! `Intent.writeToParcel` (Intent.java:12786-12857), in order:
//!
//! ```text
//!   String8 action          (writeString8: int32 byte length, UTF-8, NUL, pad; -1 = null)
//!   Uri data                (Uri.writeToParcel(out, mData): int32 type id [+ String8]; 0 = null)
//!   String8 type
//!   String8 identifier
//!   int32 flags
//!   int32 mExtendedFlags
//!   String8 package
//!   ComponentName           (ComponentName.writeToParcel(c, out): two String16, or one -1)
//!   sourceBounds            int32 1 + Rect (4 x int32)   |  int32 0
//!   categories              int32 N, N x String8 (ArraySet order = hash order); N = 0 when none
//!   selector                int32 1 + Intent             |  int32 0
//!   clipData                int32 1 + ClipData           |  int32 0
//!   int32 mContentUserHint  (default UserHandle.USER_CURRENT = -2)
//!   extras                  writeBundle: Bundle blob or int32 -1
//!   originalIntent          int32 1 + Intent             |  int32 0
//!   if preventIntentRedirect():                      (flag is_fixed_read_only; ON in the 36.1 SDK jar)
//!     mCreatorTokenInfo     int32 0   |   int32 1, strong binder (the creator token, may be null),
//!                                         int32 N, N x { int32 type, String8 key, int32 index }
//! ```
//!
//! `mLocalFlags`, `mLaunchToken` and the `Bundle` flags never travel. `readFromParcel` (:12877) mirrors this
//! (a null category string or a selector/original intent read the same way as the top level).
//!
//! `ClipData.writeToParcel` (ClipData.java:1366): `ClipDescription`, icon (`int32 0`, or `int32 1` + `Bitmap`:
//! unsupported), `int32 N`, per item `TextUtils.writeToParcel(text)`, `String8 html`, then four
//! `writeTypedObject`s: `Intent`, `IntentSender`, `Uri`, `ActivityInfo` (only written when
//! `mParcelItemActivityInfos`), and `TextLinks`. `ActivityInfo`/`TextLinks`/`Bitmap` have no length prefix and
//! belong to other crates: reading a non-null one is an error, writing writes a null one.
//!
//! `ClipDescription.writeToParcel` (ClipDescription.java:585): `TextUtils(label)`, `writeStringList(mimeTypes)`,
//! `writePersistableBundle(extras)`, `int64 timestamp`, `boolean isStyledText`, `int32 classificationStatus`,
//! `writeBundle(confidencesToBundle())` (a bundle of float entries).

use rbabi_base::Rect;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::bundle::{Bundle, PersistableBundle};
use crate::component::ComponentName;
#[allow(unused_imports)]
use crate::consts::*;
use crate::small::{IntentSender, UserHandle};
use crate::uri::Uri;
use crate::util::*;
use crate::value::{BinderRef, NamedParcelable, read_char_sequence, write_char_sequence};

/// `Intent.NestedIntentKey` (Intent.java:12441): where in an intent another intent was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedIntentKey {
    /// `NESTED_INTENT_KEY_TYPE_*`: 1 extra parcel, 2 extra parcel array, 4 extra parcel list, 8 clip data.
    pub key_type: i32,
    pub key: Option<String>,
    pub index: i32,
}

impl NestedIntentKey {
    pub const TYPE_EXTRA_PARCEL: i32 = 1 << 0;
    pub const TYPE_EXTRA_PARCEL_ARRAY: i32 = 1 << 1;
    pub const TYPE_EXTRA_PARCEL_LIST: i32 = 1 << 2;
    pub const TYPE_CLIP_DATA: i32 = 1 << 3;

    /// `Objects.hash(mType, mKey, mIndex)` (the key of an `ArraySet<NestedIntentKey>`).
    pub fn java_hash(&self) -> i32 {
        let mut h: i32 = 1;
        h = h.wrapping_mul(31).wrapping_add(self.key_type);
        h = h.wrapping_mul(31).wrapping_add(self.key.as_deref().map_or(0, java_string_hash));
        h.wrapping_mul(31).wrapping_add(self.index)
    }
}

/// `Intent.CreatorTokenInfo` (Intent.java:12431).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreatorTokenInfo {
    pub creator_token: Option<BinderRef>,
    /// The `ArraySet`'s order (hash order); see [`CreatorTokenInfo::add_nested_key`].
    pub nested_intent_keys: Option<Vec<NestedIntentKey>>,
}

impl CreatorTokenInfo {
    /// `ArraySet.add`: sorted by hash, after equal hashes; duplicates ignored.
    pub fn add_nested_key(&mut self, k: NestedIntentKey) {
        let keys = self.nested_intent_keys.get_or_insert_with(Vec::new);
        if keys.contains(&k) {
            return;
        }
        let h = k.java_hash();
        let at = keys.partition_point(|x| x.java_hash() <= h);
        keys.insert(at, k);
    }
}

/// `android.content.Intent`.
#[derive(Debug, Clone, PartialEq)]
pub struct Intent {
    pub action: Option<String>,
    pub data: Option<Uri>,
    /// `mType`
    pub mime_type: Option<String>,
    pub identifier: Option<String>,
    pub package: Option<String>,
    pub component: Option<ComponentName>,
    pub flags: i32,
    pub extended_flags: i32,
    categories: JavaStringSet,
    pub extras: Option<Bundle>,
    pub source_bounds: Option<Rect>,
    pub selector: Option<Box<Intent>>,
    pub clip_data: Option<ClipData>,
    /// `mContentUserHint`, default `UserHandle.USER_CURRENT`.
    pub content_user_hint: i32,
    pub original_intent: Option<Box<Intent>>,
    pub creator_token_info: Option<CreatorTokenInfo>,
}

impl Default for Intent {
    fn default() -> Self {
        Intent {
            action: None,
            data: None,
            mime_type: None,
            identifier: None,
            package: None,
            component: None,
            flags: 0,
            extended_flags: 0,
            categories: JavaStringSet::new(),
            extras: None,
            source_bounds: None,
            selector: None,
            clip_data: None,
            content_user_hint: UserHandle::USER_CURRENT,
            original_intent: None,
            creator_token_info: None,
        }
    }
}

/// Whether the intent carries the `CreatorTokenInfo` section at the end (`Flags.preventIntentRedirect()`).
/// `Intent.removeLaunchSecurityProtection`, a `@FlaggedApi(FLAG_PREVENT_INTENT_REDIRECT)` method, is in the
/// public `android.jar` of API 36.1, so the flag is on in the release build: UNVERIFIED for the emulator image
/// itself. Set to `false` to talk to a framework built without it.
pub fn set_prevent_intent_redirect(on: bool) {
    PREVENT_INTENT_REDIRECT.store(on, std::sync::atomic::Ordering::Relaxed);
}
pub fn prevent_intent_redirect() -> bool {
    PREVENT_INTENT_REDIRECT.load(std::sync::atomic::Ordering::Relaxed)
}
static PREVENT_INTENT_REDIRECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

impl Intent {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_action(action: &str) -> Self {
        Intent { action: Some(action.to_string()), ..Default::default() }
    }
    pub fn with_action_and_data(action: &str, data: Uri) -> Self {
        Intent { action: Some(action.to_string()), data: Some(data), ..Default::default() }
    }
    pub fn with_component(c: ComponentName) -> Self {
        Intent { component: Some(c), ..Default::default() }
    }

    pub fn set_action(&mut self, a: Option<&str>) -> &mut Self {
        self.action = a.map(String::from);
        self
    }
    /// `setData`: clears the type (as Java does).
    pub fn set_data(&mut self, d: Option<Uri>) -> &mut Self {
        self.data = d;
        self.mime_type = None;
        self
    }
    /// `setType`: clears the data.
    pub fn set_type(&mut self, t: Option<&str>) -> &mut Self {
        self.data = None;
        self.mime_type = t.map(String::from);
        self
    }
    pub fn set_data_and_type(&mut self, d: Option<Uri>, t: Option<&str>) -> &mut Self {
        self.data = d;
        self.mime_type = t.map(String::from);
        self
    }
    pub fn set_package(&mut self, p: Option<&str>) -> &mut Self {
        self.package = p.map(String::from);
        self
    }
    pub fn set_component(&mut self, c: Option<ComponentName>) -> &mut Self {
        self.component = c;
        self
    }
    pub fn add_flags(&mut self, f: i32) -> &mut Self {
        self.flags |= f;
        self
    }
    pub fn set_flags(&mut self, f: i32) -> &mut Self {
        self.flags = f;
        self
    }
    pub fn add_category(&mut self, c: &str) -> &mut Self {
        self.categories.insert(c);
        self
    }
    pub fn remove_category(&mut self, c: &str) -> &mut Self {
        self.categories.remove(c);
        self
    }
    pub fn has_category(&self, c: &str) -> bool {
        self.categories.contains(c)
    }
    /// The categories in `ArraySet` order (empty set = Java's `null`).
    pub fn categories(&self) -> &JavaStringSet {
        &self.categories
    }
    /// The extras, created empty if absent (`Intent.putExtra` territory).
    pub fn extras_mut(&mut self) -> &mut Bundle {
        self.extras.get_or_insert_with(Bundle::new)
    }
    /// `getScheme()`: the data's scheme.
    pub fn scheme(&self) -> Option<String> {
        self.data.as_ref().and_then(Uri::scheme)
    }
    /// `getAction() == action`.
    pub fn is_action(&self, a: &str) -> bool {
        self.action.as_deref() == Some(a)
    }

    /// `filterEquals`: same action, data, type, identifier, package, component and categories.
    pub fn filter_equals(&self, other: &Intent) -> bool {
        self.action == other.action
            && self.data == other.data
            && self.mime_type == other.mime_type
            && self.identifier == other.identifier
            && self.package == other.package
            && self.component == other.component
            && self.categories == other.categories
    }

    /// Reads one intent (`new Intent(Parcel)` / `readFromParcel`).
    pub fn read_checked(p: &mut Parcel) -> AbiResult<Intent> {
        let mut i = Intent::new();
        i.action = read_string8(p)?;
        i.data = Uri::read_nullable(p)?;
        i.mime_type = read_string8(p)?;
        i.identifier = read_string8(p)?;
        i.flags = p.read_i32()?;
        i.extended_flags = p.read_i32()?;
        i.package = read_string8(p)?;
        i.component = ComponentName::read_nullable(p)?;
        if p.read_i32()? != 0 {
            i.source_bounds = Some(<Rect as Parcelable>::read_from_parcel(p)?);
        }
        let n = p.read_i32()?;
        if n > 0 {
            if (n as usize) > p.data_avail() / 4 {
                return Err(AbiError::bad("category count exceeds the parcel"));
            }
            for _ in 0..n {
                let c = read_string8(p)?.ok_or_else(|| AbiError::new(UNEXPECTED_NULL, "null category"))?;
                i.categories.insert(&c);
            }
        }
        if p.read_i32()? != 0 {
            i.selector = Some(Box::new(Intent::read_checked(p)?));
        }
        if p.read_i32()? != 0 {
            i.clip_data = Some(ClipData::read_checked(p)?);
        }
        i.content_user_hint = p.read_i32()?;
        i.extras = Bundle::read_nullable(p)?;
        if p.read_i32()? != 0 {
            i.original_intent = Some(Box::new(Intent::read_checked(p)?));
        }
        if prevent_intent_redirect() && p.read_i32()? != 0 {
            let mut info = CreatorTokenInfo { creator_token: p.read_strong_binder()?.map(BinderRef), nested_intent_keys: None };
            let n = p.read_i32()?;
            if n > 0 {
                if (n as usize) > p.data_avail() / 12 {
                    return Err(AbiError::bad("nested intent key count exceeds the parcel"));
                }
                let mut keys = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let key_type = p.read_i32()?;
                    let key = read_string8(p)?;
                    let index = p.read_i32()?;
                    keys.push(NestedIntentKey { key_type, key, index });
                }
                info.nested_intent_keys = Some(keys);
            }
            i.creator_token_info = Some(info);
        }
        Ok(i)
    }
}

impl Parcelable for Intent {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_string8(p, self.action.as_deref());
        Uri::write_nullable(p, self.data.as_ref());
        write_string8(p, self.mime_type.as_deref());
        write_string8(p, self.identifier.as_deref());
        p.write_i32(self.flags);
        p.write_i32(self.extended_flags);
        write_string8(p, self.package.as_deref());
        ComponentName::write_nullable(p, self.component.as_ref());
        match &self.source_bounds {
            Some(r) => {
                p.write_i32(1);
                r.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.categories.len() as i32);
        for c in self.categories.iter() {
            write_string8(p, Some(c));
        }
        match &self.selector {
            Some(s) => {
                p.write_i32(1);
                s.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        match &self.clip_data {
            Some(c) => {
                p.write_i32(1);
                c.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.content_user_hint);
        Bundle::write_nullable(p, self.extras.as_ref());
        match &self.original_intent {
            Some(o) => {
                p.write_i32(1);
                o.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        if prevent_intent_redirect() {
            match &self.creator_token_info {
                None => p.write_i32(0),
                Some(info) => {
                    p.write_i32(1);
                    p.write_strong_binder(info.creator_token.as_ref().map(|b| &b.0));
                    match &info.nested_intent_keys {
                        Some(keys) => {
                            p.write_i32(keys.len() as i32);
                            for k in keys {
                                p.write_i32(k.key_type);
                                write_string8(p, k.key.as_deref());
                                p.write_i32(k.index);
                            }
                        }
                        None => p.write_i32(0),
                    }
                }
            }
        }
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Intent::read_checked(p).map_err(to_status)
    }
}

impl NamedParcelable for Intent {
    const CLASS_NAME: &'static str = "android.content.Intent";
}

// ---- ClipDescription -------------------------------------------------------------------------------

/// `android.content.ClipDescription`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClipDescription {
    /// The label (a plain string; a styled one is not supported).
    pub label: Option<String>,
    mime_types: Option<Vec<String>>,
    pub extras: Option<PersistableBundle>,
    pub timestamp: i64,
    pub is_styled_text: bool,
    pub classification_status: i32,
    /// `mEntityConfidence`: entity type -> confidence.
    pub entity_confidence: Vec<(String, f32)>,
}

impl ClipDescription {
    pub fn new(label: Option<&str>, mime_types: &[&str]) -> Self {
        ClipDescription {
            label: label.map(String::from),
            mime_types: Some(mime_types.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        }
    }
    pub fn mime_types(&self) -> &[String] {
        self.mime_types.as_deref().unwrap_or(&[])
    }

    pub fn read_checked(p: &mut Parcel) -> AbiResult<Self> {
        let label = read_char_sequence(p)?;
        let mime_types = read_string_list(p)?;
        let extras = PersistableBundle::read_nullable(p)?;
        let timestamp = p.read_i64()?;
        let is_styled_text = p.read_bool()?;
        let classification_status = p.read_i32()?;
        let conf = Bundle::read_nullable(p)?.ok_or_else(|| AbiError::bad("null confidence bundle"))?;
        let entity_confidence = conf
            .map()?
            .iter()
            .map(|(k, v)| (k.to_string(), if let crate::value::Value::Float(f) = v { *f } else { 0.0 }))
            .collect();
        Ok(ClipDescription { label, mime_types, extras, timestamp, is_styled_text, classification_status, entity_confidence })
    }
}

impl Parcelable for ClipDescription {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_char_sequence(p, self.label.as_deref());
        write_string_list(p, self.mime_types.as_deref());
        PersistableBundle::write_nullable(p, self.extras.as_ref());
        p.write_i64(self.timestamp);
        p.write_bool(self.is_styled_text);
        p.write_i32(self.classification_status);
        let mut conf = Bundle::new();
        for (k, v) in &self.entity_confidence {
            conf.put_float(k.clone(), *v);
        }
        conf.write_to_parcel(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Self::read_checked(p).map_err(to_status)
    }
}

impl NamedParcelable for ClipDescription {
    const CLASS_NAME: &'static str = "android.content.ClipDescription";
}

// ---- ClipData -----------------------------------------------------------------------------------

/// `ClipData.Item`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClipItem {
    pub text: Option<String>,
    pub html_text: Option<String>,
    pub intent: Option<Intent>,
    pub intent_sender: Option<IntentSender>,
    pub uri: Option<Uri>,
}

/// `android.content.ClipData` (without an icon `Bitmap`, `ActivityInfo` or `TextLinks`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipData {
    pub description: ClipDescription,
    pub items: Vec<ClipItem>,
}

impl ClipData {
    pub fn new(description: ClipDescription, items: Vec<ClipItem>) -> Self {
        ClipData { description, items }
    }
    /// `ClipData.newPlainText(label, text)` (timestamp left 0).
    pub fn new_plain_text(label: &str, text: &str) -> Self {
        ClipData {
            description: ClipDescription::new(Some(label), &["text/plain"]),
            items: vec![ClipItem { text: Some(text.to_string()), ..Default::default() }],
        }
    }
    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    pub fn read_checked(p: &mut Parcel) -> AbiResult<Self> {
        let description = ClipDescription::read_checked(p)?;
        if p.read_i32()? != 0 {
            return Err(AbiError::unsupported("ClipData icon (android.graphics.Bitmap) is not supported"));
        }
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 28 {
            return Err(AbiError::bad(format!("ClipData item count {n} exceeds the parcel")));
        }
        let mut items = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let text = read_char_sequence(p)?;
            let html_text = read_string8(p)?;
            let intent = if p.read_i32()? != 0 { Some(Intent::read_checked(p)?) } else { None };
            let intent_sender = if p.read_i32()? != 0 { IntentSender::read_nullable(p)? } else { None };
            let uri = if p.read_i32()? != 0 { Uri::read_nullable(p)? } else { None };
            if p.read_i32()? != 0 {
                return Err(AbiError::unsupported("ClipData.Item ActivityInfo is not supported (no length prefix)"));
            }
            if p.read_i32()? != 0 {
                return Err(AbiError::unsupported("ClipData.Item TextLinks is not supported (no length prefix)"));
            }
            items.push(ClipItem { text, html_text, intent, intent_sender, uri });
        }
        Ok(ClipData { description, items })
    }
}

impl Parcelable for ClipData {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.description.write_to_parcel(p);
        p.write_i32(0); // no icon
        p.write_i32(self.items.len() as i32);
        for it in &self.items {
            write_char_sequence(p, it.text.as_deref());
            write_string8(p, it.html_text.as_deref());
            rbbinder::parcelable::write_typed_object(p, it.intent.as_ref());
            rbbinder::parcelable::write_typed_object(p, it.intent_sender.as_ref());
            rbbinder::parcelable::write_typed_object(p, it.uri.as_ref());
            p.write_i32(0); // ActivityInfo (mParcelItemActivityInfos is false)
            p.write_i32(0); // TextLinks
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Self::read_checked(p).map_err(to_status)
    }
}

impl NamedParcelable for ClipData {
    const CLASS_NAME: &'static str = "android.content.ClipData";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(i: &Intent) -> Vec<u8> {
        let mut p = Parcel::new();
        i.write_to_parcel(&mut p);
        p.data().to_vec()
    }

    fn w(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn roundtrip(i: &Intent) -> Intent {
        let mut p = Parcel::new();
        i.write_to_parcel(&mut p);
        p.rewind();
        let back = Intent::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0, "unread bytes");
        back
    }

    #[test]
    fn empty_intent_golden() {
        // action -1, data 0, type -1, identifier -1, flags 0, xflags 0, package -1, component -1,
        // sourceBounds 0, categories 0, selector 0, clipData 0, userHint -2, extras -1, original 0, creator token 0
        let e = Intent::new();
        assert_eq!(wire(&e), w(&[-1, 0, -1, -1, 0, 0, -1, -1, 0, 0, 0, 0, -2, -1, 0, 0]));
        assert_eq!(roundtrip(&e), e);
    }

    #[test]
    fn main_launcher_intent_golden() {
        let mut i = Intent::with_action(ACTION_MAIN);
        i.add_category(CATEGORY_LAUNCHER);
        i.set_component(Some(ComponentName::new("com.a", "com.a.Main")));
        i.add_flags(FLAG_ACTIVITY_NEW_TASK);
        let b = wire(&i);
        // "android.intent.action.MAIN" is 26 bytes: len 26, 26 bytes + NUL, padded to 28 -> 4 + 28 bytes
        assert_eq!(&b[..4], &26i32.to_le_bytes());
        assert_eq!(&b[4..30], b"android.intent.action.MAIN");
        assert_eq!(&b[30..32], &[0, 0]);
        // then data=0, type=-1, identifier=-1, flags=0x10000000
        assert_eq!(&b[32..36], &0i32.to_le_bytes());
        assert_eq!(&b[44..48], &FLAG_ACTIVITY_NEW_TASK.to_le_bytes());
        assert_eq!(roundtrip(&i), i);
    }

    #[test]
    fn every_field_roundtrips() {
        let mut inner = Intent::with_action("inner.ACTION");
        inner.extras_mut().put_int("n", 1);
        let mut i = Intent::with_action_and_data(ACTION_VIEW, Uri::parse("content://a/b?c=d#e"));
        i.mime_type = Some("text/plain".into());
        i.identifier = Some("ident".into());
        i.package = Some("pkg".into());
        i.component = Some(ComponentName::new("p", "c"));
        i.flags = FLAG_GRANT_READ_URI_PERMISSION | FLAG_ACTIVITY_NEW_TASK;
        i.extended_flags = EXTENDED_FLAG_FILTER_MISMATCH;
        i.source_bounds = Some(Rect::new(1, 2, 3, 4));
        i.add_category("cat.b").add_category("cat.a").add_category("héllo");
        i.selector = Some(Box::new(Intent::with_action("sel.ACTION")));
        i.clip_data = Some(ClipData::new_plain_text("label", "hello"));
        i.content_user_hint = 10;
        i.extras_mut().put_string("s", "v").put_bundle("inner", {
            let mut b = Bundle::new();
            b.put_bool("x", true);
            b
        });
        i.original_intent = Some(Box::new(inner));
        let mut info = CreatorTokenInfo::default();
        info.add_nested_key(NestedIntentKey { key_type: 1, key: Some("k".into()), index: 0 });
        info.add_nested_key(NestedIntentKey { key_type: 8, key: None, index: 2 });
        i.creator_token_info = Some(info);
        let back = roundtrip(&i);
        assert_eq!(back, i);
        assert_eq!(back.scheme().as_deref(), Some("content"));
    }

    #[test]
    fn categories_are_written_in_hash_order() {
        let mut i = Intent::new();
        i.add_category("zzz").add_category("a").add_category("mm");
        let b = wire(&i);
        // 16 words before the categories count: action..sourceBounds = 9 words, then count at word 9
        let cat_off = 9 * 4;
        assert_eq!(&b[cat_off..cat_off + 4], &3i32.to_le_bytes());
        assert_eq!(&b[cat_off + 4..cat_off + 8], &1i32.to_le_bytes()); // "a" first
        assert_eq!(b[cat_off + 8], b'a');
    }

    #[test]
    fn creator_token_section_has_a_binder() {
        let tok = crate::util::test_binder();
        let mut i = Intent::new();
        i.creator_token_info = Some(CreatorTokenInfo { creator_token: Some(BinderRef(tok.clone())), nested_intent_keys: None });
        let mut p = Parcel::new();
        i.write_to_parcel(&mut p);
        p.rewind();
        let back = Intent::read_from_parcel(&mut p).unwrap();
        assert!(back.creator_token_info.unwrap().creator_token.unwrap().0.ptr_eq(&tok));
    }

    #[test]
    fn without_prevent_intent_redirect_the_section_is_absent() {
        // the flag is process global: run the toggle in one test
        set_prevent_intent_redirect(false);
        let e = Intent::new();
        let b = wire(&e);
        set_prevent_intent_redirect(true);
        assert_eq!(b, w(&[-1, 0, -1, -1, 0, 0, -1, -1, 0, 0, 0, 0, -2, -1, 0]));
    }

    #[test]
    fn extras_stay_raw_and_pass_through() {
        let mut i = Intent::new();
        i.extras_mut().put_string("a", "b").put_int("c", 3);
        let bytes = wire(&i);
        let mut p = Parcel::from_bytes(bytes.clone());
        let back = Intent::read_from_parcel(&mut p).unwrap();
        assert!(back.extras.as_ref().unwrap().is_raw(), "the extras blob is not decoded unless asked");
        assert_eq!(wire(&back), bytes, "re-writing a read intent reproduces the bytes");
        assert_eq!(back.extras.as_ref().unwrap().get_int("c"), 3);
    }

    #[test]
    fn truncated_intent_is_an_error() {
        let mut i = Intent::with_action(ACTION_VIEW);
        i.add_category("c");
        let b = wire(&i);
        for cut in [0, 3, 10, b.len() - 4] {
            let mut p = Parcel::from_bytes(b[..cut].to_vec());
            assert!(Intent::read_from_parcel(&mut p).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn filter_equals_and_helpers() {
        let mut a = Intent::with_action(ACTION_VIEW);
        a.add_category("x");
        let mut b = a.clone();
        b.extras_mut().put_int("ignored", 1);
        assert!(a.filter_equals(&b));
        b.set_package(Some("other"));
        assert!(!a.filter_equals(&b));
        assert_eq!(Intent::new().content_user_hint, UserHandle::USER_CURRENT);
    }

    #[test]
    fn set_data_and_type_follow_java() {
        let mut i = Intent::new();
        i.set_data_and_type(Some(Uri::parse("a:b")), Some("x/y"));
        i.set_data(Some(Uri::parse("c:d")));
        assert_eq!(i.mime_type, None);
        i.set_type(Some("x/y"));
        assert_eq!(i.data, None);
    }

    #[test]
    fn matches_a_filter_through_the_intent() {
        let mut f = crate::filter::IntentFilter::with_action(ACTION_MAIN);
        f.add_category(CATEGORY_LAUNCHER);
        let mut i = Intent::with_action(ACTION_MAIN);
        i.add_category(CATEGORY_LAUNCHER);
        assert!(f.match_intent(&i) >= 0);
        i.add_category("other");
        assert_eq!(f.match_intent(&i), crate::filter::NO_MATCH_CATEGORY);
    }

    // ---- ClipData ----------------------------------------------------------------------

    #[test]
    fn clip_description_golden() {
        let mut d = ClipDescription::new(Some("l"), &["text/plain"]);
        d.timestamp = 5;
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        let words = p.data();
        // label: kind 1, String8 "l" (len 1, 'l' NUL pad)
        assert_eq!(&words[..4], &1i32.to_le_bytes());
        assert_eq!(&words[4..8], &1i32.to_le_bytes());
        assert_eq!(&words[8..12], &[b'l', 0, 0, 0]);
        // mime list: N=1, String16 "text/plain"
        assert_eq!(&words[12..16], &1i32.to_le_bytes());
        p.rewind();
        let back = ClipDescription::read_from_parcel(&mut p).unwrap();
        assert_eq!(back, d);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn clip_data_roundtrip_with_items() {
        let mut c = ClipData::new_plain_text("lbl", "text");
        c.items.push(ClipItem {
            html_text: Some("<b>x</b>".into()),
            intent: Some(Intent::with_action("a.B")),
            uri: Some(Uri::parse("content://x/1")),
            ..Default::default()
        });
        c.description.entity_confidence = vec![("email".into(), 0.5)];
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        p.rewind();
        let back = ClipData::read_from_parcel(&mut p).unwrap();
        assert_eq!(back, c);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn clip_data_with_icon_or_activity_info_is_rejected() {
        let c = ClipData::new_plain_text("l", "t");
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        let mut bytes = p.data().to_vec();
        // flip the icon marker: it follows the description; find it by re-writing the description
        let mut dp = Parcel::new();
        c.description.write_to_parcel(&mut dp);
        let icon_at = dp.data_size();
        bytes[icon_at] = 1;
        let e = ClipData::read_checked(&mut Parcel::from_bytes(bytes)).unwrap_err();
        assert_eq!(e.status, BAD_TYPE);
        assert!(e.message.contains("Bitmap"));
    }

    #[test]
    fn clip_data_inside_an_intent_keeps_intents_in_items() {
        let mut c = ClipData::new_plain_text("l", "t");
        c.items[0].intent = Some(Intent::with_action("nested.A"));
        let mut i = Intent::new();
        i.clip_data = Some(c);
        assert_eq!(roundtrip(&i), i);
    }
}
