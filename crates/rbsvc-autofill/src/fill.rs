//! `FillRequest`, `FillContext`, `SaveRequest` (written to the service) and `FillResponse`, `Dataset`, `SaveInfo` (read from it).
//!
//! Wire: `service/autofill/{FillRequest,FillContext,SaveRequest,FillResponse,Dataset,SaveInfo,InlinePresentation}.java`
//! `writeToParcel` / `CREATOR`; `Parcel.writeParcelable` is `class name String16` (null = null string) then the body.
//! A `FillResponse` carries `RemoteViews`, validators... the parts a credential provider does not use are refused with
//! `BAD_TYPE` (documented limit): the response is then dropped and the session ends like after an `onFailure`.

use rbabi_intent::{Bundle, Intent};
use rbautofill::model::*;
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};
use rbsvc_ime::wire::{read_text, write_text};

use crate::assist::*;
use crate::remoteviews::*;
use crate::slice::*;

pub const FILL_CONTEXT_CLASS: &str = "android.service.autofill.FillContext";
pub const AUTOFILL_ID_CLASS: &str = "android.view.autofill.AutofillId";
pub const INTENT_SENDER_CLASS: &str = "android.content.IntentSender";
pub const INLINE_PRESENTATION_SPEC_CLASS: &str = "android.widget.inline.InlinePresentationSpec";
pub const PARCELED_LIST_SLICE_CLASS: &str = "android.content.pm.ParceledListSlice";
pub const DATASET_CLASS: &str = "android.service.autofill.Dataset";

fn count(p: &mut Parcel) -> PResult<Option<usize>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if n as usize > p.data_avail() / 4 + 1 {
        return Err(NOT_ENOUGH_DATA);
    }
    Ok(Some(n as usize))
}

/// `Parcel.readParcelableArray(AutofillId)`.
fn read_id_array(p: &mut Parcel) -> PResult<Vec<AutofillId>> {
    let Some(n) = count(p)? else { return Ok(Vec::new()) };
    let mut v = Vec::new();
    for _ in 0..n {
        if p.read_string16()?.is_some() {
            v.push(read_autofill_id(p)?);
        }
    }
    Ok(v)
}

fn write_id_array(p: &mut Parcel, v: &[AutofillId]) {
    p.write_i32(v.len() as i32);
    for i in v {
        p.write_string16(Some(AUTOFILL_ID_CLASS));
        write_autofill_id(p, i);
    }
}

/// `Parcel.readParcelable(IntentSender)`: class name, binder.
fn read_intent_sender(p: &mut Parcel, store: &mut dyn HandleStore) -> PResult<Option<Handle>> {
    if p.read_string16()?.is_none() {
        return Ok(None);
    }
    Ok(p.read_strong_binder()?.map(|b| store.put_binder(b)))
}

fn read_typed_opt<T>(p: &mut Parcel, f: impl Fn(&mut Parcel) -> PResult<T>) -> PResult<Vec<Option<T>>> {
    let Some(n) = count(p)? else { return Ok(Vec::new()) };
    let mut v = Vec::new();
    for _ in 0..n {
        v.push(if p.read_i32()? == 0 { None } else { Some(f(p)?) });
    }
    Ok(v)
}

/// `SaveInfo.writeToParcel` read back.
fn read_save_info(p: &mut Parcel, store: &mut dyn HandleStore) -> PResult<SaveInfo> {
    let save_type = p.read_i32()?;
    let required_ids = read_id_array(p)?;
    let optional_ids = read_id_array(p)?;
    let _negative_style = p.read_i32()?;
    let negative_action = read_intent_sender(p, store)?;
    let _positive_style = p.read_i32()?;
    let description = read_text(p)?;
    if p.read_string16()?.is_some() {
        return Err(crate::remoteviews::bad("fill.rs:83")); // CustomDescription
    }
    if p.read_string16()?.is_some() {
        return Err(crate::remoteviews::bad("fill.rs:86")); // validator
    }
    if let Some(n) = count(p)? {
        if n > 0 {
            return Err(crate::remoteviews::bad("fill.rs:90")); // sanitizers
        }
    }
    let trigger_id = if p.read_string16()?.is_some() { Some(read_autofill_id(p)?) } else { None };
    let flags = p.read_i32()?;
    Ok(SaveInfo { save_type, required_ids, optional_ids, description, flags, trigger_id, negative_action })
}

/// `Dataset.writeToParcel` read back (the body, after the class name).
pub fn read_dataset(p: &mut Parcel, store: &mut dyn HandleStore) -> PResult<Dataset> {
    let menu = read_remote_views_parcelable(p)?;
    let _dialog = read_remote_views_parcelable(p)?;
    let inline = read_inline_presentation_parcelable(p)?;
    let _tooltip = read_inline_presentation_parcelable(p)?;
    let ids = read_typed_opt(p, read_autofill_id)?;
    let values = read_typed_opt(p, read_value)?;
    let presentations = read_typed_opt(p, |p| {
        let mut t = Vec::new();
        skip_remote_views(p, true, &mut t, 0)?;
        Ok(Presented { texts: t })
    })?;
    let _dialogs = read_typed_opt(p, |p| {
        let mut t = Vec::new();
        skip_remote_views(p, true, &mut t, 0)?;
        Ok(())
    })?;
    let inlines = read_typed_opt(p, |p| {
        // typed element: byte flg, typed slice, typed spec
        let _ = p.read_i8()?;
        let slice = if p.read_i32()? != 0 { read_slice(p)? } else { SliceTree::default() };
        if p.read_i32()? != 0 {
            for _ in 0..4 {
                p.read_i32()?;
            }
            Bundle::read_nullable(p).map_err(|e| crate::remoteviews::bad_value(&format!(concat!(file!(), ":", line!(), " {:?}"), e)))?;
        }
        Ok(slice)
    })?;
    let _inline_tooltips = read_typed_opt(p, |p| {
        let _ = p.read_i8()?;
        if p.read_i32()? != 0 {
            read_slice(p)?;
        }
        if p.read_i32()? != 0 {
            for _ in 0..4 {
                p.read_i32()?;
            }
            Bundle::read_nullable(p).map_err(|e| crate::remoteviews::bad_value(&format!(concat!(file!(), ":", line!(), " {:?}"), e)))?;
        }
        Ok(())
    })?;
    // DatasetFieldFilter: writeSerializable(Pattern): null string, or class name + byte[]
    let _filters = read_typed_opt(p, |p| {
        if p.read_string16()?.is_some() {
            p.read_byte_array()?;
        }
        Ok(())
    })?;
    let _datatypes = p.read_string_array()?;
    if p.read_string16()?.is_some() {
        return Err(crate::remoteviews::bad("fill.rs:150")); // ClipData content
    }
    let authentication = read_intent_sender(p, store)?;
    let id = p.read_string16()?;
    let _eligible = p.read_i32()?;
    if p.read_i32()? != 0 {
        Intent::read_from_parcel(p)?; // credentialFillInIntent
    }
    let menu_text = menu.as_ref().and_then(|m| m.label());
    let menu_sub = menu.as_ref().and_then(|m| m.sublabel());
    let inline_text = inline.as_ref().and_then(|s| s.texts().into_iter().next().map(|t| t.1));
    let mut d = Dataset { id, authentication, label: menu_text.clone().or(inline_text), sub_label: menu_sub, ..Default::default() };
    for (i, fid) in ids.into_iter().enumerate() {
        let Some(fid) = fid else { continue };
        let label = presentations.get(i).cloned().flatten().and_then(|x| x.label()).or_else(|| inlines.get(i).cloned().flatten().and_then(|s| s.texts().into_iter().next().map(|t| t.1)));
        d.fields.push(DatasetField { id: fid, value: values.get(i).cloned().flatten(), label, kind: None });
    }
    Ok(d)
}

/// `Parcel.readParcelable(ParceledListSlice.class)` of `Dataset`s: inline elements, then the retriever for the rest.
fn read_dataset_slice(p: &mut Parcel, store: &mut dyn HandleStore) -> PResult<Vec<Dataset>> {
    if p.read_string16()?.is_none() {
        return Ok(Vec::new());
    }
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(Vec::new());
    }
    if n as usize > 4096 {
        return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
    }
    p.read_string16()?; // writeParcelableCreator(first element)
    let mut out = Vec::new();
    while (out.len() as i32) < n {
        if p.read_i32()? == 0 {
            break;
        }
        out.push(read_dataset(p, store)?);
    }
    if (out.len() as i32) < n {
        let retriever: SpIBinder = p.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
        while (out.len() as i32) < n {
            let mut d = Parcel::new();
            d.write_i32(out.len() as i32);
            let mut r = retriever.transact(rbbinder::FIRST_CALL_TRANSACTION, &d, 0)?;
            rbbinder::Status::read_header(&mut r).map_err(|e| crate::remoteviews::bad_value(&format!(concat!(file!(), ":", line!(), " {:?}"), e)))?;
            let before = out.len();
            while (out.len() as i32) < n && r.read_i32()? != 0 {
                out.push(read_dataset(&mut r, store)?);
            }
            if out.len() == before {
                return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
            }
        }
    }
    Ok(out)
}

/// `FillResponse.writeToParcel` read back (the body).
pub fn read_fill_response(p: &mut Parcel, store: &mut dyn HandleStore) -> PResult<Response> {
    let datasets = read_dataset_slice(p, store)?;
    let save_info = if p.read_string16()?.is_some() { Some(read_save_info(p, store)?) } else { None };
    let client_state = if p.read_string16()?.is_some() { Some(store.put_bundle(Bundle::read_from_parcel(p)?)) } else { None };
    let auth_ids = read_id_array(p)?;
    let auth_sender = read_intent_sender(p, store)?;
    let presentation = read_remote_views_parcelable(p)?;
    let inline = read_inline_presentation_parcelable(p)?;
    let _tooltip = read_inline_presentation_parcelable(p)?;
    let _dialog = read_remote_views_parcelable(p)?;
    let _dialog_header = read_remote_views_parcelable(p)?;
    if p.read_string16()?.is_some() {
        p.read_strong_binder()?; // dialogPendingIntent: PendingIntent
    }
    let _trigger_ids = read_id_array(p)?;
    let _header = read_remote_views_parcelable(p)?;
    let _footer = read_remote_views_parcelable(p)?;
    if p.read_string16()?.is_some() {
        return Err(crate::remoteviews::bad("fill.rs:228")); // UserData
    }
    let ignored_ids = read_id_array(p)?;
    let disable_duration_ms = p.read_i64()?;
    let _classification_ids = read_id_array(p)?;
    if let Some(n) = count(p)? {
        if n > 0 {
            return Err(crate::remoteviews::bad("fill.rs:235")); // FieldClassification[]
        }
    }
    p.read_i32()?; // icon
    p.read_i32()?; // service display name
    p.read_i32()?; // show fill dialog icon
    p.read_i32()?; // show save dialog icon
    let flags = p.read_i32()?;
    let _cancel = p.read_i32_array()?;
    let request_id = p.read_i32()?;
    let authentication = auth_sender.map(|sender| ResponseAuth {
        ids: auth_ids,
        sender,
        label: presentation.and_then(|x| x.label()).or_else(|| inline.and_then(|s| s.texts().into_iter().next().map(|t| t.1))),
    });
    Ok(Response { request_id, datasets, save_info, client_state, authentication, ignored_ids, disable_duration_ms, flags })
}

// ---------------------------------------------------------------------------------------------------------------
// what we write to the service
// ---------------------------------------------------------------------------------------------------------------

/// One `FillContext` for the wire: the channel binder the service pulls the structure from.
pub struct ContextWire<'a> {
    pub request_id: i32,
    pub structure: &'a Structure,
    pub channel: &'a SpIBinder,
    pub focused: &'a AutofillId,
}

/// `FillContext.writeToParcel`.
pub fn write_fill_context(p: &mut Parcel, c: &ContextWire) {
    p.write_i32(c.request_id);
    p.write_i32(1);
    write_structure_ref(p, c.structure, c.channel);
    write_autofill_id_typed(p, Some(c.focused));
}

/// The `android.view.inputmethod.InlineSuggestionsRequest` of a keyboard that shows `max` chips (`rbime`: the shell keyboard).
pub fn write_inline_request(p: &mut Parcel, max: i32, host_package: &str, display: i32) {
    p.write_i32(0); // flg: no host input token, no tooltip spec
    p.write_i32(max);
    // one InlinePresentationSpec (min 100x40, max 480x56 px; empty style), as a parcelable list
    p.write_i32(1);
    p.write_string16(Some(INLINE_PRESENTATION_SPEC_CLASS));
    for v in [100, 40, 480, 56] {
        p.write_i32(v);
    }
    Bundle::write_nullable(p, Some(&Bundle::new()));
    p.write_string16(Some(host_package));
    p.write_i32(1); // supported locales: LocaleList(typed): the tags
    p.write_string8(Some("en-US"));
    Bundle::write_nullable(p, Some(&Bundle::new()));
    p.write_strong_binder(None); // host input token
    p.write_i32(display);
}

/// `InlineSuggestionsRequest.<init>(Parcel)`: `(maxSuggestionCount, hostPackageName, hostDisplayId, spec count)`.
pub fn read_inline_request(p: &mut Parcel) -> PResult<(i32, String, i32, usize)> {
    let flg = p.read_i32()?;
    let max = p.read_i32()?;
    let n = p.read_i32()?.max(0) as usize;
    for _ in 0..n {
        p.read_string16()?; // class name
        for _ in 0..4 {
            p.read_i32()?;
        }
        Bundle::read_nullable(p).map_err(|e| crate::remoteviews::bad_value(&format!(concat!(file!(), ":", line!(), " {:?}"), e)))?;
    }
    let host = p.read_string16()?.unwrap_or_default();
    if p.read_i32()? != 0 {
        p.read_string8()?; // LocaleList
    }
    Bundle::read_nullable(p).map_err(|e| crate::remoteviews::bad_value(&format!(concat!(file!(), ":", line!(), " {:?}"), e)))?;
    p.read_strong_binder()?; // host input token
    let display = p.read_i32()?;
    if flg & 0x80 != 0 && p.read_i32()? != 0 {
        for _ in 0..4 {
            p.read_i32()?;
        }
        Bundle::read_nullable(p).map_err(|e| crate::remoteviews::bad_value(&format!(concat!(file!(), ":", line!(), " {:?}"), e)))?;
    }
    Ok((max, host, display, n))
}

pub struct FillRequestWire<'a> {
    pub id: i32,
    pub contexts: Vec<ContextWire<'a>>,
    pub hints: Vec<String>,
    pub client_state: Option<Bundle>,
    pub flags: i32,
    pub inline_max: Option<(i32, &'a str, i32)>,
}

/// `FillRequest.writeToParcel` (without a `delayedFillIntentSender`).
pub fn write_fill_request(p: &mut Parcel, r: &FillRequestWire) {
    let mut flg = 0;
    if r.client_state.is_some() {
        flg |= 0x8;
    }
    if r.inline_max.is_some() {
        flg |= 0x20;
    }
    p.write_i32(flg);
    p.write_i32(r.id);
    p.write_i32(r.contexts.len() as i32);
    for c in &r.contexts {
        p.write_string16(Some(FILL_CONTEXT_CLASS));
        write_fill_context(p, c);
    }
    let hints: Vec<Option<String>> = r.hints.iter().cloned().map(Some).collect();
    p.write_string_array(Some(&hints));
    if let Some(b) = &r.client_state {
        b.write_to_parcel(p);
    }
    p.write_i32(r.flags);
    if let Some((max, host, display)) = r.inline_max {
        p.write_i32(1);
        write_inline_request(p, max, host, display);
    }
}

/// `SaveRequest.writeToParcel`.
pub fn write_save_request(p: &mut Parcel, contexts: &[ContextWire], client_state: Option<&Bundle>, dataset_ids: &[String]) {
    p.write_i32(contexts.len() as i32);
    for c in contexts {
        p.write_i32(1);
        write_fill_context(p, c);
    }
    Bundle::write_nullable(p, client_state);
    let ids: Vec<Option<String>> = dataset_ids.iter().cloned().map(Some).collect();
    p.write_string_array(Some(&ids));
}

// ---------------------------------------------------------------------------------------------------------------
// writers of responses (fixtures for the tests; the real ones are written by the service app's framework)
// ---------------------------------------------------------------------------------------------------------------

/// What a test provider answers.
pub struct DatasetFixture<'a> {
    pub id: &'a str,
    pub fields: Vec<(AutofillId, Option<Value>, &'a str)>,
    pub menu: &'a str,
    pub authentication: Option<&'a SpIBinder>,
}

fn write_presentation(p: &mut Parcel, ai: &rbabi_app::ApplicationInfo, text: &str) {
    write_simple(p, ai, 0x0109_0003, &[(0x0102_0014, text)]);
}

/// `Dataset.writeToParcel`.
pub fn write_dataset_fixture(p: &mut Parcel, ai: &rbabi_app::ApplicationInfo, d: &DatasetFixture) {
    p.write_string16(Some(RemoteViewsClass::NAME));
    write_presentation(p, ai, d.menu);
    p.write_string16(None); // dialog presentation
    p.write_string16(None); // inline
    p.write_string16(None); // inline tooltip
    let n = d.fields.len() as i32;
    p.write_i32(n);
    for f in &d.fields {
        p.write_i32(1);
        write_autofill_id(p, &f.0);
    }
    p.write_i32(n);
    for f in &d.fields {
        match &f.1 {
            Some(v) => {
                p.write_i32(1);
                write_value(p, v);
            }
            None => p.write_i32(0),
        }
    }
    p.write_i32(n);
    for f in &d.fields {
        p.write_i32(1);
        write_presentation(p, ai, f.2);
    }
    p.write_i32(n); // dialog presentations (all null)
    for _ in &d.fields {
        p.write_i32(0);
    }
    p.write_i32(0); // inline presentations
    p.write_i32(0); // inline tooltips
    p.write_i32(n); // filters
    for _ in &d.fields {
        p.write_i32(1);
        p.write_string16(None);
    }
    let types: Vec<Option<String>> = d.fields.iter().map(|_| None).collect();
    p.write_string_array(Some(&types));
    p.write_string16(None); // content
    match d.authentication {
        Some(b) => {
            p.write_string16(Some(INTENT_SENDER_CLASS));
            p.write_strong_binder(Some(b));
        }
        None => p.write_string16(None),
    }
    p.write_string16(Some(d.id));
    p.write_i32(0);
    p.write_i32(0); // credentialFillInIntent
}

pub struct RemoteViewsClass;
impl RemoteViewsClass {
    pub const NAME: &'static str = CLASS;
}

/// `FillResponse.writeToParcel` for datasets, an optional `SaveInfo(type, required ids)` and an optional response authentication.
pub fn write_fill_response_fixture(
    p: &mut Parcel,
    ai: &rbabi_app::ApplicationInfo,
    datasets: &[DatasetFixture],
    save: Option<(i32, &[AutofillId], i32)>,
    auth: Option<(&[AutofillId], &SpIBinder, &str)>,
    request_id: i32,
) {
    if datasets.is_empty() {
        p.write_string16(None);
    } else {
        p.write_string16(Some(PARCELED_LIST_SLICE_CLASS));
        p.write_i32(datasets.len() as i32);
        p.write_string16(Some(DATASET_CLASS));
        for d in datasets {
            p.write_i32(1);
            write_dataset_fixture(p, ai, d);
        }
    }
    match save {
        None => p.write_string16(None),
        Some((ty, ids, flags)) => {
            p.write_string16(Some("android.service.autofill.SaveInfo"));
            p.write_i32(ty);
            write_id_array(p, ids);
            p.write_i32(-1); // optional ids
            p.write_i32(0); // negative style
            p.write_string16(None); // negative listener
            p.write_i32(0); // positive style
            write_text(p, None); // description
            p.write_string16(None); // custom description
            p.write_string16(None); // validator
            p.write_i32(-1); // sanitizer keys
            p.write_string16(None); // trigger
            p.write_i32(flags);
        }
    }
    p.write_string16(None); // client state
    match auth {
        Some((ids, sender, label)) => {
            write_id_array(p, ids);
            p.write_string16(Some(INTENT_SENDER_CLASS));
            p.write_strong_binder(Some(sender));
            p.write_string16(Some(CLASS));
            write_presentation(p, ai, label);
        }
        None => {
            p.write_i32(-1);
            p.write_string16(None);
            p.write_string16(None);
        }
    }
    p.write_string16(None); // inline
    p.write_string16(None); // inline tooltip
    p.write_string16(None); // dialog presentation
    p.write_string16(None); // dialog header
    p.write_string16(None); // dialog pending intent
    p.write_i32(-1); // fill dialog trigger ids
    p.write_string16(None); // header
    p.write_string16(None); // footer
    p.write_string16(None); // user data
    p.write_i32(-1); // ignored ids
    p.write_i64(0);
    p.write_i32(-1); // field classification ids
    p.write_i32(-1); // detected field types
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(0); // flags
    p.write_i32_array(None);
    p.write_i32(request_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handles::Handles;

    fn ai() -> rbabi_app::ApplicationInfo {
        let mut a = rbabi_app::ApplicationInfo::default();
        a.item.package_name = Some("org.example.vault".into());
        a
    }

    #[test]
    fn dataset_roundtrip() {
        let d = DatasetFixture { id: "alice", fields: vec![(AutofillId::view(1), Some(Value::text("alice")), "alice"), (AutofillId::view(2), Some(Value::text("pw")), "alice")], menu: "Alice's account", authentication: None };
        let mut p = Parcel::new();
        write_presentation(&mut p, &ai(), "x");
        p.rewind();
        let mut texts = Vec::new();
        let r = skip_remote_views(&mut p, true, &mut texts, 0);
        assert!(r.is_ok(), "remote views: {r:?} at {}/{}", p.data_position(), p.data_size());
        assert_eq!(texts, ["x"]);
        assert_eq!(p.data_avail(), 0);
        let mut p = Parcel::new();
        write_dataset_fixture(&mut p, &ai(), &d);
        p.rewind();
        let h = Handles::new();
        let got = read_dataset(&mut p, &mut h.for_session(1)).unwrap_or_else(|e| panic!("dataset: {e} at {}/{}", p.data_position(), p.data_size()));
        assert_eq!(p.data_avail(), 0);
        assert_eq!(got.id.as_deref(), Some("alice"));
        assert_eq!(got.label.as_deref(), Some("Alice's account"));
        assert_eq!(got.fields.len(), 2);
        assert_eq!(got.fields[1].value, Some(Value::text("pw")));
        assert_eq!(got.fields[0].label.as_deref(), Some("alice"));
    }

    #[test]
    fn response_roundtrip_with_save_info_and_authentication() {
        let sender = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "x".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        let ds = [DatasetFixture { id: "a", fields: vec![(AutofillId::view(1), Some(Value::text("u")), "A")], menu: "A", authentication: Some(&sender) }];
        let ids = [AutofillId::view(2), AutofillId::virtual_int(7, 3)];
        let mut p = Parcel::new();
        write_fill_response_fixture(&mut p, &ai(), &ds, Some((save_type::PASSWORD, &ids[..], save_flags::SAVE_ON_ALL_VIEWS_INVISIBLE)), Some((&[AutofillId::view(1)][..], &sender, "Unlock")), 4);
        p.rewind();
        let h = Handles::new();
        let r = read_fill_response(&mut p, &mut h.for_session(9)).unwrap_or_else(|e| panic!("response: {e} at {}/{}", p.data_position(), p.data_size()));
        assert_eq!(p.data_avail(), 0);
        assert_eq!(r.request_id, 4);
        assert_eq!(r.datasets.len(), 1);
        assert!(r.datasets[0].authentication.is_some());
        let si = r.save_info.unwrap();
        assert_eq!((si.save_type, si.required_ids.clone(), si.flags), (save_type::PASSWORD, ids.to_vec(), 1));
        let a = r.authentication.unwrap();
        assert_eq!((a.ids, a.label.as_deref()), (vec![AutofillId::view(1)], Some("Unlock")));
        assert!(h.binder(a.sender).unwrap().ptr_eq(&sender));
        // the empty response
        let mut p = Parcel::new();
        write_fill_response_fixture(&mut p, &ai(), &[], None, None, 1);
        p.rewind();
        let r = read_fill_response(&mut p, &mut h.for_session(9)).unwrap();
        assert!(r.is_empty());
        assert_eq!(p.data_avail(), 0);
    }
}
