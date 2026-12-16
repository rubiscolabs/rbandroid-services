//! Hand-written parcelables of the input method framework, bit-exact to Android 16 QPR2
//! (`frameworks/base/core/java/android/view/inputmethod/*.java`, `com/android/internal/inputmethod/*.java`).
//!
//! Each type has `write(&self, &mut Parcel)` = `writeToParcel` and `read(&mut Parcel)` = `CREATOR.createFromParcel`
//! (no typed-object marker: the caller adds it where the AIDL does). The Java source lines they follow
//! are cited on each item. Types that exist in the `rbime` core use the core type; the fields the core does not
//! keep (spans, `hint`, extras...) are written as null/empty and skipped on read.

use rbabi_intent::{Bundle, PersistableBundle, Uri};
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::wire::*;
use rbime::*;

fn abi(e: rbabi_intent::AbiError) -> StatusT {
    e.status
}

// ===========================================================================================
// InputConnectionCommandHeader (InputConnectionCommandHeader.java: writeInt(mSessionId))
// ===========================================================================================

/// `com.android.internal.inputmethod.InputConnectionCommandHeader`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputConnectionCommandHeader(pub i32);

impl InputConnectionCommandHeader {
    /// As an `in` argument of an AIDL method: typed-object marker then the int.
    pub fn write_arg(&self, p: &mut Parcel) {
        p.write_i32(1);
        p.write_i32(self.0);
    }
    pub fn read_arg(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        Ok(InputConnectionCommandHeader(p.read_i32()?))
    }
}

// ===========================================================================================
// InputBindResult (InputBindResult.java:283 writeToParcel)
// ===========================================================================================

/// What `InputBindResult.writeToParcel` writes for `result`, with the session already turned into a binder.
/// `accessibilitySessions` and `channel` are always null (the core never produces them).
pub fn write_input_bind_result(p: &mut Parcel, r: &InputBindResult, session: Option<&SpIBinder>) {
    p.write_i32(r.result as i32);
    p.write_strong_binder(session); // writeStrongInterface(method)
    p.write_i32(-1); // accessibilitySessions == null
    p.write_i32(0); // channel == null
    p.write_string16(r.id.as_deref());
    p.write_i32(r.sequence);
    p.write_bool(r.is_input_method_suppressing_spell_checker);
}

/// `InputBindResult(Parcel)` (:240): what a client (or a test acting as one) reads.
#[derive(Debug, Clone)]
pub struct ReadBindResult {
    pub result: i32,
    pub method: Option<SpIBinder>,
    pub has_accessibility_sessions: bool,
    pub has_channel: bool,
    pub id: Option<String>,
    pub sequence: i32,
    pub is_input_method_suppressing_spell_checker: bool,
}

pub fn read_input_bind_result(p: &mut Parcel) -> PResult<ReadBindResult> {
    let result = p.read_i32()?;
    let method = p.read_strong_binder()?;
    let n = p.read_i32()?;
    for _ in 0..n.max(0) {
        p.read_i32()?;
        p.read_strong_binder()?;
    }
    let has_channel = p.read_i32()? != 0;
    if has_channel {
        return Err(BAD_TYPE); // InputChannel is never sent by this service
    }
    Ok(ReadBindResult {
        result,
        method,
        has_accessibility_sessions: n >= 0,
        has_channel,
        id: p.read_string16()?,
        sequence: p.read_i32()?,
        is_input_method_suppressing_spell_checker: p.read_bool()?,
    })
}

// ===========================================================================================
// AutofillId (AutofillId.java:300), kept only so EditorInfo round-trips
// ===========================================================================================

/// `android.view.autofill.AutofillId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutofillId {
    pub view_id: i32,
    pub flags: i32,
    pub session_id: i32,
    pub virtual_int: i32,
    pub virtual_long: i64,
}

impl AutofillId {
    pub const FLAG_IS_VIRTUAL_INT: i32 = 0x1;
    pub const FLAG_IS_VIRTUAL_LONG: i32 = 0x2;
    pub const FLAG_HAS_SESSION: i32 = 0x4;
    pub const CLASS_NAME: &'static str = "android.view.autofill.AutofillId";

    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.view_id);
        p.write_i32(self.flags);
        if self.flags & Self::FLAG_HAS_SESSION != 0 {
            p.write_i32(self.session_id);
        }
        if self.flags & Self::FLAG_IS_VIRTUAL_INT != 0 {
            p.write_i32(self.virtual_int);
        } else if self.flags & Self::FLAG_IS_VIRTUAL_LONG != 0 {
            p.write_i64(self.virtual_long);
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let view_id = p.read_i32()?;
        let flags = p.read_i32()?;
        let session_id = if flags & Self::FLAG_HAS_SESSION != 0 { p.read_i32()? } else { 0 };
        let mut a = AutofillId { view_id, flags, session_id, virtual_int: 0, virtual_long: 0 };
        if flags & Self::FLAG_IS_VIRTUAL_INT != 0 {
            a.virtual_int = p.read_i32()?;
        } else if flags & Self::FLAG_IS_VIRTUAL_LONG != 0 {
            a.virtual_long = p.read_i64()?;
        }
        Ok(a)
    }
}

// ===========================================================================================
// SurroundingText (SurroundingText.java:126)
// ===========================================================================================

pub fn write_surrounding_text(p: &mut Parcel, s: &SurroundingText) {
    write_text(p, Some(&s.text));
    p.write_i32(s.selection_start);
    p.write_i32(s.selection_end);
    p.write_i32(s.offset);
}

pub fn read_surrounding_text(p: &mut Parcel) -> PResult<SurroundingText> {
    let text = read_text(p)?.unwrap_or_default();
    Ok(SurroundingText { text, selection_start: p.read_i32()?, selection_end: p.read_i32()?, offset: p.read_i32()? })
}

// ===========================================================================================
// EditorInfo (EditorInfo.java:1365 writeToParcel / :1408 createFromParcel)
// ===========================================================================================

/// Release value of the aconfig flag `android.view.inputmethod.editorinfo_handwriting_enabled`
/// (`is_fixed_read_only`): it adds `mIsStylusHandwritingEnabled` to the parcel. UNVERIFIED: not in the checkout;
/// the API is public since U, so the release build has it on.
pub const EDITORINFO_HANDWRITING_ENABLED: bool = true;

/// `UserHandle.writeToParcel(UserHandle, Parcel)`: the identifier, `USER_NULL` (-10000) for null.
fn write_user(p: &mut Parcel, u: Option<i32>) {
    p.write_i32(u.unwrap_or(USER_NULL));
}
fn read_user(p: &mut Parcel) -> PResult<Option<i32>> {
    let v = p.read_i32()?;
    Ok(if v == USER_NULL { None } else { Some(v) })
}

/// The full wire form of `android.view.inputmethod.EditorInfo`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WireEditorInfo {
    pub input_type: i32,
    pub ime_options: i32,
    pub private_ime_options: Option<String>,
    pub internal_ime_options: i32,
    pub action_label: Option<String>,
    pub action_id: i32,
    pub initial_sel_start: i32,
    pub initial_sel_end: i32,
    pub initial_caps_mode: i32,
    pub initial_tool_type: i32,
    pub hint_text: Option<String>,
    pub label: Option<String>,
    pub package_name: Option<String>,
    pub autofill_id: Option<AutofillId>,
    pub field_id: i32,
    pub field_name: Option<String>,
    pub extras: Option<Bundle>,
    pub supported_handwriting_gesture_types: i32,
    pub supported_handwriting_gesture_preview_types: i32,
    pub stylus_handwriting_enabled: bool,
    pub initial_surrounding_text: Option<SurroundingText>,
    /// `LocaleList` representation (`"en-US,fr"`); empty = `hintLocales == null`.
    pub hint_locales: String,
    pub content_mime_types: Option<Vec<String>>,
    pub target_input_method_user: Option<i32>,
    pub writing_tools_enabled: bool,
    pub target_device_policy_user: Option<i32>,
}

impl WireEditorInfo {
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.input_type);
        p.write_i32(self.ime_options);
        p.write_string16(self.private_ime_options.as_deref());
        p.write_i32(self.internal_ime_options);
        write_text(p, self.action_label.as_deref());
        p.write_i32(self.action_id);
        p.write_i32(self.initial_sel_start);
        p.write_i32(self.initial_sel_end);
        p.write_i32(self.initial_caps_mode);
        p.write_i32(self.initial_tool_type);
        write_text(p, self.hint_text.as_deref());
        write_text(p, self.label.as_deref());
        p.write_string16(self.package_name.as_deref());
        // writeParcelable(autofillId): null = writeString(null); else class name then the body
        match &self.autofill_id {
            None => p.write_string16(None),
            Some(a) => {
                p.write_string16(Some(AutofillId::CLASS_NAME));
                a.write(p);
            }
        }
        p.write_i32(self.field_id);
        p.write_string16(self.field_name.as_deref());
        Bundle::write_nullable(p, self.extras.as_ref());
        p.write_i32(self.supported_handwriting_gesture_types);
        p.write_i32(self.supported_handwriting_gesture_preview_types);
        if EDITORINFO_HANDWRITING_ENABLED {
            p.write_bool(self.stylus_handwriting_enabled);
        }
        p.write_bool(self.initial_surrounding_text.is_some());
        if let Some(s) = &self.initial_surrounding_text {
            write_surrounding_text(p, s);
        }
        p.write_string8(Some(&self.hint_locales)); // LocaleList.writeToParcel
        write_string_array(p, self.content_mime_types.as_deref());
        write_user(p, self.target_input_method_user);
        p.write_bool(self.writing_tools_enabled);
        write_user(p, self.target_device_policy_user);
    }

    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let mut e = WireEditorInfo {
            input_type: p.read_i32()?,
            ime_options: p.read_i32()?,
            private_ime_options: p.read_string16()?,
            internal_ime_options: p.read_i32()?,
            action_label: read_text(p)?,
            action_id: p.read_i32()?,
            initial_sel_start: p.read_i32()?,
            initial_sel_end: p.read_i32()?,
            initial_caps_mode: p.read_i32()?,
            initial_tool_type: p.read_i32()?,
            hint_text: read_text(p)?,
            label: read_text(p)?,
            package_name: p.read_string16()?,
            ..Default::default()
        };
        e.autofill_id = match p.read_string16()? {
            None => None,
            Some(c) if c == AutofillId::CLASS_NAME => Some(AutofillId::read(p)?),
            Some(_) => return Err(BAD_TYPE),
        };
        e.field_id = p.read_i32()?;
        e.field_name = p.read_string16()?;
        e.extras = Bundle::read_nullable(p).map_err(abi)?;
        e.supported_handwriting_gesture_types = p.read_i32()?;
        e.supported_handwriting_gesture_preview_types = p.read_i32()?;
        if EDITORINFO_HANDWRITING_ENABLED {
            e.stylus_handwriting_enabled = p.read_bool()?;
        }
        if p.read_bool()? {
            e.initial_surrounding_text = Some(read_surrounding_text(p)?);
        }
        e.hint_locales = p.read_string8()?.unwrap_or_default();
        e.content_mime_types = read_string_array(p)?;
        e.target_input_method_user = read_user(p)?;
        e.writing_tools_enabled = p.read_bool()?;
        e.target_device_policy_user = read_user(p)?;
        Ok(e)
    }

    /// The part the core keeps.
    pub fn to_core(&self) -> EditorInfo {
        EditorInfo {
            input_type: self.input_type,
            ime_options: self.ime_options,
            private_ime_options: self.private_ime_options.clone(),
            action_label: self.action_label.clone(),
            action_id: self.action_id,
            initial_sel_start: self.initial_sel_start,
            initial_sel_end: self.initial_sel_end,
            initial_caps_mode: self.initial_caps_mode,
            hint_text: self.hint_text.clone(),
            label: self.label.clone(),
            package_name: self.package_name.clone().unwrap_or_default(),
            field_id: self.field_id,
            field_name: self.field_name.clone(),
            hint_locales: if self.hint_locales.is_empty() {
                None
            } else {
                Some(self.hint_locales.split(',').map(str::to_string).collect())
            },
            content_mime_types: self.content_mime_types.clone().unwrap_or_default(),
            target_input_method_user: self.target_input_method_user,
            initial_tool_type: self.initial_tool_type,
        }
    }

    pub fn from_core(e: &EditorInfo) -> Self {
        WireEditorInfo {
            input_type: e.input_type,
            ime_options: e.ime_options,
            private_ime_options: e.private_ime_options.clone(),
            action_label: e.action_label.clone(),
            action_id: e.action_id,
            initial_sel_start: e.initial_sel_start,
            initial_sel_end: e.initial_sel_end,
            initial_caps_mode: e.initial_caps_mode,
            initial_tool_type: e.initial_tool_type,
            hint_text: e.hint_text.clone(),
            label: e.label.clone(),
            package_name: Some(e.package_name.clone()),
            field_id: e.field_id,
            field_name: e.field_name.clone(),
            hint_locales: e.hint_locales.as_ref().map(|l| l.join(",")).unwrap_or_default(),
            content_mime_types: if e.content_mime_types.is_empty() { None } else { Some(e.content_mime_types.clone()) },
            target_input_method_user: e.target_input_method_user,
            ..Default::default()
        }
    }
}

// ===========================================================================================
// InputMethodSubtype (InputMethodSubtype.java:883 writeToParcel / :426 ctor) and the array wrapper
// ===========================================================================================

pub fn write_subtype(p: &mut Parcel, s: &InputMethodSubtype) {
    p.write_i32(s.name_res_id);
    write_text(p, Some(&s.name_override));
    p.write_i32(0); // mLayoutLabelResId
    write_text(p, Some("")); // mLayoutLabelNonLocalized
    p.write_string8(Some("")); // mPkLanguageTag
    p.write_string8(Some("")); // mPkLayoutType
    p.write_i32(s.icon_res_id);
    p.write_string16(Some(&s.locale));
    p.write_string16(Some(&s.language_tag));
    p.write_string16(Some(&s.mode));
    p.write_string16(Some(&s.extra_value));
    p.write_i32(s.is_auxiliary as i32);
    p.write_i32(s.overrides_implicitly_enabled_subtype as i32);
    p.write_i32(s.hash_code());
    p.write_i32(s.subtype_id);
    p.write_i32(s.is_ascii_capable as i32);
}

pub fn read_subtype(p: &mut Parcel) -> PResult<InputMethodSubtype> {
    let name_res_id = p.read_i32()?;
    let name_override = read_text(p)?.unwrap_or_default();
    p.read_i32()?; // layout label res
    read_text(p)?; // layout label non localized
    p.read_string8()?; // pk language tag
    p.read_string8()?; // pk layout type
    let icon_res_id = p.read_i32()?;
    let locale = p.read_string16()?.unwrap_or_default();
    let language_tag = p.read_string16()?.unwrap_or_else(|| "__NONE__".to_string());
    let mode = p.read_string16()?.unwrap_or_default();
    let extra_value = p.read_string16()?.unwrap_or_default();
    let is_auxiliary = p.read_i32()? == 1;
    let overrides_implicitly_enabled_subtype = p.read_i32()? == 1;
    let _hash = p.read_i32()?;
    let subtype_id = p.read_i32()?;
    let is_ascii_capable = p.read_i32()? == 1;
    Ok(InputMethodSubtype {
        name_res_id,
        name_override,
        icon_res_id,
        locale,
        language_tag,
        mode,
        extra_value,
        is_auxiliary,
        overrides_implicitly_enabled_subtype,
        is_ascii_capable,
        subtype_id,
    })
}

/// `InputMethodSubtypeArray.writeToParcel` (InputMethodSubtypeArray.java:75): count; when non-zero the
/// decompressed size and the GZIP of `Parcel.writeTypedArray(subtypes)` as a byte array.
pub fn write_subtype_array(p: &mut Parcel, v: &[InputMethodSubtype]) {
    use std::io::Write;
    if v.is_empty() {
        p.write_i32(0);
        return;
    }
    let mut inner = Parcel::new();
    write_typed_list(&mut inner, Some(v), |s, p| write_subtype(p, s)); // writeTypedArray == typed list layout
    let raw = inner.data().to_vec();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&raw).expect("gzip to memory");
    let gz = enc.finish().expect("gzip to memory");
    p.write_i32(v.len() as i32);
    p.write_i32(raw.len() as i32);
    p.write_byte_array(Some(&gz));
}

pub fn read_subtype_array(p: &mut Parcel) -> PResult<Vec<InputMethodSubtype>> {
    use std::io::Read;
    let n = p.read_i32()?;
    if n < 0 {
        return Err(BAD_VALUE);
    }
    if n == 0 {
        return Ok(Vec::new());
    }
    let size = p.read_i32()?;
    let gz = p.read_byte_array()?.ok_or(UNEXPECTED_NULL)?;
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut raw).map_err(|_| BAD_VALUE)?;
    if raw.len() != size as usize {
        return Err(BAD_VALUE);
    }
    let mut inner = Parcel::from_bytes(raw);
    let v = read_typed_list(&mut inner, read_subtype)?.unwrap_or_default();
    if v.len() != n as usize {
        return Err(BAD_VALUE);
    }
    Ok(v)
}

// ===========================================================================================
// InputMethodInfo (InputMethodInfo.java:1090 writeToParcel / :543 ctor), ResolveInfo (ResolveInfo.java:478)
// ===========================================================================================

/// Describes the IME service for `InputMethodInfo.mService` (a `ResolveInfo` holding a `ServiceInfo`).
/// The integrator may replace the default (a system service of the IME's package) with the real one.
pub fn default_service_info(imi: &InputMethodInfo) -> rbabi_app::ServiceInfo {
    let mut app = rbabi_app::ApplicationInfo::default();
    app.item.package_name = Some(imi.package_name.clone());
    app.process_name = Some(imi.package_name.clone());
    let mut ci = rbabi_app::ComponentInfo::new(app, &imi.service_name);
    ci.exported = true;
    let mut s = rbabi_app::ServiceInfo::new(ci);
    s.permission = Some("android.permission.BIND_INPUT_METHOD".to_string());
    s
}

/// `ResolveInfo.writeToParcel` for a service resolve info (`serviceInfo != null`, no filter).
fn write_resolve_info(p: &mut Parcel, svc: &rbabi_app::ServiceInfo) {
    p.write_i32(2);
    svc.write(p);
    p.write_i32(0); // filter == null
    p.write_i32(0); // priority
    p.write_i32(0); // preferredOrder
    p.write_i32(0); // match
    p.write_i32(0); // specificIndex
    p.write_i32(0); // labelRes
    write_text(p, None); // nonLocalizedLabel
    p.write_i32(0); // icon
    p.write_string8(None); // resolvePackageName
    p.write_i32(USER_CURRENT); // targetUserId
    p.write_i32(1); // system
    p.write_i32(0); // noResourceId
    p.write_i32(0); // iconResourceId
    p.write_i32(0); // handleAllWebDataURI
    p.write_i32(0); // mAutoResolutionAllowed
    p.write_i32(0); // isInstantAppAvailable
    p.write_i32(USER_CURRENT); // userHandle -> USER_CURRENT when null
}

fn read_resolve_info(p: &mut Parcel) -> PResult<Option<rbabi_app::ServiceInfo>> {
    let kind = p.read_i32()?;
    let svc = if kind == 2 { Some(rbabi_app::ServiceInfo::read(p)?) } else { return Err(BAD_TYPE) };
    if p.read_i32()? != 0 {
        return Err(BAD_TYPE); // IntentFilter: never produced here
    }
    for _ in 0..5 {
        p.read_i32()?; // priority, preferredOrder, match, specificIndex, labelRes
    }
    read_text(p)?;
    p.read_i32()?;
    p.read_string8()?;
    for _ in 0..8 {
        p.read_i32()?;
    }
    Ok(svc)
}

/// `InputMethodInfo.writeToParcel`. `service` is the `ResolveInfo`'s `ServiceInfo` (default: [`default_service_info`]).
pub fn write_input_method_info(p: &mut Parcel, i: &InputMethodInfo, service: Option<&rbabi_app::ServiceInfo>) {
    p.write_string16(Some(&i.id));
    p.write_string16(i.settings_activity.as_deref());
    p.write_string8(None); // mLanguageSettingsActivityName
    p.write_i32(i.is_default_resource_id);
    p.write_i32(i.is_aux_ime as i32);
    p.write_i32(i.supports_switching_to_next_input_method as i32);
    p.write_i32(i.inline_suggestions_enabled as i32);
    p.write_i32(0); // mSupportsInlineSuggestionsWithTouchExploration
    p.write_bool(i.suppresses_spell_checker);
    p.write_bool(i.should_show_in_input_method_picker);
    p.write_bool(i.is_vr_only);
    p.write_bool(i.is_virtual_device_only);
    match service {
        Some(s) => write_resolve_info(p, s),
        None => write_resolve_info(p, &default_service_info(i)),
    }
    write_subtype_array(p, &i.subtypes);
    p.write_i32(i.config_changes);
    p.write_bool(i.supports_stylus_handwriting);
    p.write_bool(i.supports_connectionless_stylus_handwriting);
    p.write_string8(None); // mStylusHandwritingSettingsActivityAttr
}

pub fn read_input_method_info(p: &mut Parcel) -> PResult<InputMethodInfo> {
    let id = p.read_string16()?.unwrap_or_default();
    let settings_activity = p.read_string16()?;
    p.read_string8()?;
    let is_default_resource_id = p.read_i32()?;
    let is_aux_ime = p.read_i32()? == 1;
    let supports_switching_to_next_input_method = p.read_i32()? == 1;
    let inline_suggestions_enabled = p.read_i32()? == 1;
    p.read_i32()?;
    let suppresses_spell_checker = p.read_bool()?;
    let should_show_in_input_method_picker = p.read_bool()?;
    let is_vr_only = p.read_bool()?;
    let is_virtual_device_only = p.read_bool()?;
    let svc = read_resolve_info(p)?.ok_or(BAD_TYPE)?;
    let subtypes = read_subtype_array(p)?;
    let config_changes = p.read_i32()?;
    let supports_stylus_handwriting = p.read_bool()?;
    let supports_connectionless_stylus_handwriting = p.read_bool()?;
    p.read_string8()?;
    let package_name = svc.component.item.package_name.clone().unwrap_or_default();
    Ok(InputMethodInfo {
        id,
        package_name,
        service_name: svc.component.item.name.clone().unwrap_or_default(),
        settings_activity,
        subtypes,
        is_default_resource_id,
        is_aux_ime,
        is_system: true,
        supports_switching_to_next_input_method,
        inline_suggestions_enabled,
        suppresses_spell_checker,
        supports_stylus_handwriting,
        supports_connectionless_stylus_handwriting,
        should_show_in_input_method_picker,
        is_vr_only,
        is_virtual_device_only,
        config_changes,
    })
}

/// `InputMethodInfoSafeList.writeToParcel` (:`writeBlob(mBuffer)`): the blob is `writeTypedArray(infos)`;
/// an empty list is a null blob (`-1`).
pub fn write_input_method_info_safe_list(p: &mut Parcel, infos: &[InputMethodInfo]) -> PResult<()> {
    if infos.is_empty() {
        p.write_i32(-1);
        return Ok(());
    }
    let mut inner = Parcel::new();
    write_typed_list(&mut inner, Some(infos), |i, p| write_input_method_info(p, i, None));
    write_blob(p, inner.data())
}

pub fn read_input_method_info_safe_list(p: &mut Parcel) -> PResult<Vec<InputMethodInfo>> {
    match read_blob(p)? {
        None => Ok(Vec::new()),
        Some(b) => {
            let mut inner = Parcel::from_bytes(b);
            Ok(read_typed_list(&mut inner, read_input_method_info)?.unwrap_or_default())
        }
    }
}

// ===========================================================================================
// Small input-connection parcelables
// ===========================================================================================

/// `ExtractedTextRequest` (:56).
pub fn write_extracted_text_request(p: &mut Parcel, r: &ExtractedTextRequest) {
    p.write_i32(r.token);
    p.write_i32(r.flags);
    p.write_i32(r.hint_max_lines);
    p.write_i32(r.hint_max_chars);
}
pub fn read_extracted_text_request(p: &mut Parcel) -> PResult<ExtractedTextRequest> {
    Ok(ExtractedTextRequest { token: p.read_i32()?, flags: p.read_i32()?, hint_max_lines: p.read_i32()?, hint_max_chars: p.read_i32()? })
}

/// `ExtractedText` (:104): text, startOffset, partialStartOffset, partialEndOffset, selectionStart,
/// selectionEnd, flags, hint (`null`).
pub fn write_extracted_text(p: &mut Parcel, t: &ExtractedText) {
    write_text(p, Some(&t.text));
    p.write_i32(t.start_offset);
    p.write_i32(t.partial_start_offset);
    p.write_i32(t.partial_end_offset);
    p.write_i32(t.selection_start);
    p.write_i32(t.selection_end);
    p.write_i32(t.flags);
    write_text(p, None); // hint
}
pub fn read_extracted_text(p: &mut Parcel) -> PResult<ExtractedText> {
    let text = read_text(p)?.unwrap_or_default();
    let t = ExtractedText {
        text,
        start_offset: p.read_i32()?,
        partial_start_offset: p.read_i32()?,
        partial_end_offset: p.read_i32()?,
        selection_start: p.read_i32()?,
        selection_end: p.read_i32()?,
        flags: p.read_i32()?,
    };
    read_text(p)?; // hint
    Ok(t)
}

/// `TextAttribute` (:`writeStringList(suggestions)`, `writePersistableBundle(extras)`).
pub fn write_text_attribute(p: &mut Parcel, a: &TextAttribute) {
    write_string_list(p, Some(&a.text_conversion_suggestions));
    PersistableBundle::write_nullable(p, Some(&PersistableBundle::new()));
}
pub fn read_text_attribute(p: &mut Parcel) -> PResult<TextAttribute> {
    let s = read_string_list(p)?.unwrap_or_default();
    PersistableBundle::read_nullable(p).map_err(abi)?;
    Ok(TextAttribute { text_conversion_suggestions: s })
}

/// `CompletionInfo` (:146): long id, int position, text, label.
pub fn write_completion_info(p: &mut Parcel, c: &CompletionInfo) {
    p.write_i64(c.id);
    p.write_i32(c.position);
    write_text(p, c.text.as_deref());
    write_text(p, c.label.as_deref());
}
pub fn read_completion_info(p: &mut Parcel) -> PResult<CompletionInfo> {
    Ok(CompletionInfo { id: p.read_i64()?, position: p.read_i32()?, text: read_text(p)?, label: read_text(p)? })
}

/// `CorrectionInfo` (:82): offset, oldText, newText.
pub fn write_correction_info(p: &mut Parcel, c: &CorrectionInfo) {
    p.write_i32(c.offset);
    write_text(p, Some(&c.old_text));
    write_text(p, Some(&c.new_text));
}
pub fn read_correction_info(p: &mut Parcel) -> PResult<CorrectionInfo> {
    Ok(CorrectionInfo { offset: p.read_i32()?, old_text: read_text(p)?.unwrap_or_default(), new_text: read_text(p)?.unwrap_or_default() })
}

/// `InputEvent.PARCEL_TOKEN_KEY_EVENT`.
const PARCEL_TOKEN_KEY_EVENT: i32 = 2;

/// `KeyEvent.writeToParcel` (:4140), id `0`, display 0, no HMAC.
pub fn write_key_event(p: &mut Parcel, k: &KeyEvent) {
    p.write_i32(PARCEL_TOKEN_KEY_EVENT);
    p.write_i32(0); // mId
    p.write_i32(k.device_id);
    p.write_i32(k.source);
    p.write_i32(0); // mDisplayId
    p.write_byte_array(None); // mHmac
    p.write_i32(k.action);
    p.write_i32(k.key_code);
    p.write_i32(k.repeat);
    p.write_i32(k.meta_state);
    p.write_i32(k.scan_code);
    p.write_i32(k.flags);
    p.write_i64(k.down_time);
    p.write_i64(k.event_time);
    p.write_string16(k.characters.as_deref());
}
pub fn read_key_event(p: &mut Parcel) -> PResult<KeyEvent> {
    if p.read_i32()? != PARCEL_TOKEN_KEY_EVENT {
        return Err(BAD_TYPE);
    }
    p.read_i32()?; // id
    let device_id = p.read_i32()?;
    let source = p.read_i32()?;
    p.read_i32()?; // display
    p.read_byte_array()?; // hmac
    Ok(KeyEvent {
        device_id,
        source,
        action: p.read_i32()?,
        key_code: p.read_i32()?,
        repeat: p.read_i32()?,
        meta_state: p.read_i32()?,
        scan_code: p.read_i32()?,
        flags: p.read_i32()?,
        down_time: p.read_i64()?,
        event_time: p.read_i64()?,
        characters: p.read_string16()?,
    })
}

/// `InputContentInfo` (:245): content Uri, owner user id, `ClipDescription`, link Uri, token flag (0).
pub fn write_input_content_info(p: &mut Parcel, c: &InputContentInfo) {
    use rbbinder::Parcelable;
    Uri::write_nullable(p, Some(&Uri::parse(&c.content_uri)));
    p.write_i32(0); // mContentUriOwnerUserId
    let mimes: Vec<&str> = c.description_mime_types.iter().map(String::as_str).collect();
    rbabi_intent::intent::ClipDescription::new(Some(""), &mimes).write_to_parcel(p);
    Uri::write_nullable(p, c.link_uri.as_deref().map(Uri::parse).as_ref());
    p.write_i32(0); // mUriToken == null
}
pub fn read_input_content_info(p: &mut Parcel) -> PResult<InputContentInfo> {
    let uri = Uri::read_nullable(p).map_err(abi)?.ok_or(UNEXPECTED_NULL)?;
    p.read_i32()?;
    let d = rbabi_intent::intent::ClipDescription::read_checked(p).map_err(abi)?;
    let link = Uri::read_nullable(p).map_err(abi)?;
    if p.read_i32()? == 1 {
        p.read_strong_binder()?;
    }
    Ok(InputContentInfo {
        content_uri: uri.to_string(),
        description_mime_types: d.mime_types().to_vec(),
        link_uri: link.map(|u| u.to_string()),
    })
}

/// `CursorAnchorInfo.writeToParcel` (:182). `mHashCode` = `Objects.hashCode(composingText) * 31 +
/// Arrays.hashCode(matrix)` (:583-587); no character bounds, editor bounds, line bounds or text appearance.
pub fn write_cursor_anchor_info(p: &mut Parcel, c: &CursorAnchorInfo) {
    let h = c.composing_text.as_deref().map(java_hash).unwrap_or(0).wrapping_mul(31).wrapping_add(float_array_hash(&c.matrix));
    p.write_i32(h);
    p.write_i32(c.selection_start);
    p.write_i32(c.selection_end);
    p.write_i32(c.composing_text_start);
    write_text(p, c.composing_text.as_deref());
    p.write_i32(c.insertion_marker_flags);
    p.write_f32(c.insertion_marker_horizontal);
    p.write_f32(c.insertion_marker_top);
    p.write_f32(c.insertion_marker_baseline);
    p.write_f32(c.insertion_marker_bottom);
    p.write_i32(0); // mCharacterBoundsArray
    p.write_i32(0); // mEditorBoundsInfo
    write_f32_array(p, Some(&c.matrix));
    write_f32_array(p, None); // mVisibleLineBounds
    p.write_i32(0); // mTextAppearanceInfo
}

pub fn read_cursor_anchor_info(p: &mut Parcel) -> PResult<CursorAnchorInfo> {
    let _hash = p.read_i32()?;
    let mut c = CursorAnchorInfo {
        selection_start: p.read_i32()?,
        selection_end: p.read_i32()?,
        composing_text_start: p.read_i32()?,
        ..Default::default()
    };
    c.composing_text = read_text(p)?;
    c.insertion_marker_flags = p.read_i32()?;
    c.insertion_marker_horizontal = p.read_f32()?;
    c.insertion_marker_top = p.read_f32()?;
    c.insertion_marker_baseline = p.read_f32()?;
    c.insertion_marker_bottom = p.read_f32()?;
    // SparseRectFArray: keys (int[]), coordinates (float[]), flags (int[])
    if p.read_i32()? != 0 {
        p.read_i32_array()?;
        read_f32_array(p)?;
        p.read_i32_array()?;
    }
    // EditorBoundsInfo: hash, RectF?, RectF?
    if p.read_i32()? != 0 {
        p.read_i32()?;
        for _ in 0..2 {
            if p.read_i32()? != 0 {
                for _ in 0..4 {
                    p.read_f32()?;
                }
            }
        }
    }
    if let Some(m) = read_f32_array(p)? {
        for (i, v) in m.iter().take(9).enumerate() {
            c.matrix[i] = *v;
        }
    }
    read_f32_array(p)?; // visible line bounds
    // TextAppearanceInfo (TextAppearanceInfo.java:261)
    if p.read_i32()? != 0 {
        p.read_f32()?; // textSize
        p.read_string8()?; // LocaleList
        p.read_bool()?; // allCaps
        p.read_string8()?; // system font family
        p.read_i32()?; // weight
        p.read_i32()?; // style
        for _ in 0..3 {
            p.read_f32()?; // shadow dx dy radius
        }
        p.read_i32()?; // shadow colour
        p.read_bool()?;
        p.read_bool()?;
        p.read_f32()?; // letter spacing
        p.read_string8()?;
        p.read_string8()?;
        p.read_i32()?;
        p.read_i32()?;
        p.read_f32()?; // scaleX
        for _ in 0..4 {
            p.read_i32()?;
        }
    }
    Ok(c)
}

/// `Parcel.writeBundle` of string pairs (the core's `Bundle` type is string pairs).
pub fn bundle_from_pairs(v: &[(String, String)]) -> Bundle {
    let mut b = Bundle::new();
    for (k, s) in v {
        b.put_string(k.clone(), s.clone());
    }
    b
}

/// The string entries of a bundle (other value types are dropped, documented).
pub fn pairs_from_bundle(b: &Bundle) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for k in b.keys() {
        match b.get(&k) {
            Some(v) => {
                if let Some(s) = v.as_str() {
                    out.push((k, s.to_string()));
                } else if let Some(i) = v.as_i32() {
                    out.push((k, i.to_string()));
                } else if let Some(b) = v.as_bool() {
                    out.push((k, b.to_string()));
                }
            }
            None => {}
        }
    }
    out
}
