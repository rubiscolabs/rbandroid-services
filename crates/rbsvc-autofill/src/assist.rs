//! `android.app.assist.AssistStructure` over its transfer channel.
//!
//! An app answers `requestAssistContextExtras` with an `AssistStructure` parcel that holds only the task, the activity and a
//! `SendChannel` binder; whoever wants the data pulls it with `transact(TRANSACTION_XFER)` (`ParcelTransferReader`). We are both
//! ends: [`pull`] reads the app's structure into the core's [`Structure`]; [`StructureChannel`] is the binder we hand the autofill
//! service so it can pull ours (with the values of fields the user typed hidden, `sanitizeForParceling(true)`).
//!
//! Wire, all from `core/java/android/app/assist/AssistStructure.java` (`ParcelTransferWriter`, `ParcelTransferReader`,
//! `ViewNode.writeSelfToParcel` / `initializeFromParcelWithoutChildren`, `WindowNode`) and `os/Pooled{String,}{Reader,Writer}.java`:
//!
//! ```text
//! AssistStructure.writeToParcel: int taskId, ComponentName (null = pkg null), int isHome, strong binder channel
//! XFER reply:  int flags, int autofillFlags, long start, long end, int nWindows,
//!              [pool: int count] then per window: int 0x11111111, x, y, w, h, CharSequence title, int displayId,
//!                                    root view; per view: int 0x22222222, view body, [int nChildren, children...]
//!              pooled string = int idx (>= 0: known) or int -(idx+1) followed by String16
//! ```
//! A transfer that exceeds the IPC size is continued with `int 0, strong binder token`: [`pull`] follows it; the writer sends
//! everything in one reply (structures here are small; a reply over the binder limit fails the call, which the service reports).

use std::collections::HashMap;
use std::sync::Arc;

use rbabi_intent::{Bundle, ComponentName};
use rbautofill::model::*;
use rbbinder::status::*;
use rbbinder::{Parcel, Parcelable, Remotable, SpIBinder, FIRST_CALL_TRANSACTION};
use rbsvc_ime::wire::{read_f32_array, read_text, write_f32_array, write_text};

pub const DESCRIPTOR: &str = "android.app.AssistStructure";
pub const TRANSACTION_XFER: u32 = FIRST_CALL_TRANSACTION + 1;
const VALIDATE_WINDOW_TOKEN: i32 = 0x1111_1111;
const VALIDATE_VIEW_TOKEN: i32 = 0x2222_2222;

use rbbinder::PResult;

/// What the adapter keeps for the core (`Bundle`s of nodes, `IntentSender` binders...).
pub trait HandleStore {
    fn put_bundle(&mut self, b: Bundle) -> Handle;
    fn put_binder(&mut self, b: SpIBinder) -> Handle;
}

// ViewNode flag bits (AssistStructure.java:~690-725)
const FLAGS_ALL_CONTROL: i32 = 0xffff_0000u32 as i32;
const FLAGS_HAS_MIME_TYPES: i32 = 0x8000_0000u32 as i32;
const FLAGS_HAS_MATRIX: i32 = 0x4000_0000;
const FLAGS_HAS_ALPHA: i32 = 0x2000_0000;
const FLAGS_HAS_ELEVATION: i32 = 0x1000_0000;
const FLAGS_HAS_SCROLL: i32 = 0x0800_0000;
const FLAGS_HAS_LARGE_COORDS: i32 = 0x0400_0000;
const FLAGS_HAS_CONTENT_DESCRIPTION: i32 = 0x0200_0000;
const FLAGS_HAS_TEXT: i32 = 0x0100_0000;
const FLAGS_HAS_COMPLEX_TEXT: i32 = 0x0080_0000;
const FLAGS_HAS_EXTRAS: i32 = 0x0040_0000;
const FLAGS_HAS_ID: i32 = 0x0020_0000;
const FLAGS_HAS_CHILDREN: i32 = 0x0010_0000;
const FLAGS_HAS_URL_DOMAIN: i32 = 0x0008_0000;
const FLAGS_HAS_INPUT_TYPE: i32 = 0x0004_0000;
const FLAGS_HAS_URL_SCHEME: i32 = 0x0002_0000;
const FLAGS_HAS_LOCALE_LIST: i32 = 0x0001_0000;
const AF_VIEW_ID: i32 = 0x1;
const AF_VIRTUAL_VIEW_ID: i32 = 0x2;
const AF_VALUE: i32 = 0x4;
const AF_TYPE: i32 = 0x8;
const AF_HINTS: i32 = 0x10;
const AF_OPTIONS: i32 = 0x20;
const AF_HTML_INFO: i32 = 0x40;
const AF_TEXT_ID_ENTRY: i32 = 0x80;
const AF_MIN_EMS: i32 = 0x100;
const AF_MAX_EMS: i32 = 0x200;
const AF_MAX_LENGTH: i32 = 0x400;
const AF_SESSION_ID: i32 = 0x800;
const AF_HINT_ID_ENTRY: i32 = 0x1000;

pub const AUTOFILL_VALUE_CLASS: &str = "android.view.autofill.AutofillValue";
pub const HTML_INFO_CLASS: &str = "android.app.assist.AssistStructure$HtmlInfoNode";
pub const LOCALE_LIST_CLASS: &str = "android.os.LocaleList";

// ---------------------------------------------------------------------------------------------------------------
// AutofillId / AutofillValue (also used by the manager and the service calls)
// ---------------------------------------------------------------------------------------------------------------

/// `AutofillId.writeToParcel` (`FLAG_IS_VIRTUAL_INT` 1, `FLAG_IS_VIRTUAL_LONG` 2, `FLAG_HAS_SESSION` 4).
pub fn write_autofill_id(p: &mut Parcel, id: &AutofillId) {
    p.write_i32(id.view_id);
    let mut f = 0;
    match id.virtual_id {
        Some(Virtual::Int(_)) => f |= 1,
        Some(Virtual::Long(_)) => f |= 2,
        None => {}
    }
    if id.session_id.is_some() {
        f |= 4;
    }
    p.write_i32(f);
    if let Some(s) = id.session_id {
        p.write_i32(s);
    }
    match id.virtual_id {
        Some(Virtual::Int(v)) => p.write_i32(v),
        Some(Virtual::Long(v)) => p.write_i64(v),
        None => {}
    }
}

pub fn read_autofill_id(p: &mut Parcel) -> PResult<AutofillId> {
    let view_id = p.read_i32()?;
    let flags = p.read_i32()?;
    let session_id = if flags & 4 != 0 { Some(p.read_i32()?) } else { None };
    let virtual_id = if flags & 1 != 0 {
        Some(Virtual::Int(p.read_i32()?))
    } else if flags & 2 != 0 {
        Some(Virtual::Long(p.read_i64()?))
    } else {
        None
    };
    Ok(AutofillId { view_id, virtual_id, session_id })
}

/// `Parcel.writeTypedObject(autofillId)`.
pub fn write_autofill_id_typed(p: &mut Parcel, id: Option<&AutofillId>) {
    match id {
        None => p.write_i32(0),
        Some(i) => {
            p.write_i32(1);
            write_autofill_id(p, i);
        }
    }
}

pub fn read_autofill_id_typed(p: &mut Parcel) -> PResult<Option<AutofillId>> {
    if p.read_i32()? == 0 { Ok(None) } else { read_autofill_id(p).map(Some) }
}

/// `AutofillValue.writeToParcel` (type, then the value; text is a `CharSequence`).
pub fn write_value(p: &mut Parcel, v: &Value) {
    match v {
        Value::Text(s) => {
            p.write_i32(1);
            write_text(p, Some(s.expose()));
        }
        Value::Toggle(b) => {
            p.write_i32(2);
            p.write_i32(*b as i32);
        }
        Value::List(i) => {
            p.write_i32(3);
            p.write_i32(*i);
        }
        Value::Date(d) => {
            p.write_i32(4);
            p.write_i64(*d);
        }
    }
}

pub fn read_value(p: &mut Parcel) -> PResult<Value> {
    match p.read_i32()? {
        1 => Ok(Value::Text(Secret::new(read_text(p)?.unwrap_or_default()))),
        2 => Ok(Value::Toggle(p.read_i32()? != 0)),
        3 => Ok(Value::List(p.read_i32()?)),
        4 => Ok(Value::Date(p.read_i64()?)),
        _ => Err(BAD_VALUE),
    }
}

/// `Parcel.writeTypedObject(autofillValue)`.
pub fn write_value_typed(p: &mut Parcel, v: Option<&Value>) {
    match v {
        None => p.write_i32(0),
        Some(v) => {
            p.write_i32(1);
            write_value(p, v);
        }
    }
}

pub fn read_value_typed(p: &mut Parcel) -> PResult<Option<Value>> {
    if p.read_i32()? == 0 { Ok(None) } else { read_value(p).map(Some) }
}

/// `Parcel.writeParcelable(autofillValue)`: class name then the value; null = a null string.
fn write_value_parcelable(p: &mut Parcel, v: Option<&Value>) {
    match v {
        None => p.write_string16(None),
        Some(v) => {
            p.write_string16(Some(AUTOFILL_VALUE_CLASS));
            write_value(p, v);
        }
    }
}

fn read_value_parcelable(p: &mut Parcel) -> PResult<Option<Value>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(_) => read_value(p).map(Some),
    }
}

/// `Parcel.readCharSequenceArray` / `writeCharSequenceArray`.
fn read_cs_array(p: &mut Parcel) -> PResult<Option<Vec<Option<String>>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(NOT_ENOUGH_DATA);
    }
    (0..n).map(|_| read_text(p)).collect::<PResult<Vec<_>>>().map(Some)
}

fn write_cs_array(p: &mut Parcel, v: &[Option<String>]) {
    p.write_i32(v.len() as i32);
    for s in v {
        write_text(p, s.as_deref());
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the writer
// ---------------------------------------------------------------------------------------------------------------

struct PoolWriter {
    start: usize,
    next: i32,
    pool: HashMap<Option<String>, i32>,
}

impl PoolWriter {
    fn new(out: &mut Parcel) -> PoolWriter {
        let start = out.data_position();
        out.write_i32(0);
        PoolWriter { start, next: 0, pool: HashMap::new() }
    }
    fn write(&mut self, out: &mut Parcel, s: Option<&str>) {
        let key = s.map(str::to_string);
        if let Some(i) = self.pool.get(&key) {
            out.write_i32(*i);
        } else {
            self.pool.insert(key, self.next);
            out.write_i32(-(self.next + 1));
            out.write_string16(s);
            self.next += 1;
        }
    }
    fn finish(self, out: &mut Parcel) {
        let pos = out.data_position();
        out.set_data_position(self.start).expect("inside the parcel");
        out.write_i32(self.next);
        out.set_data_position(pos).expect("inside the parcel");
    }
}

/// `ViewNode.writeSelfToParcel`; returns the flags written (`FLAGS_HAS_CHILDREN` tells the caller to write the children).
fn write_view_self(out: &mut Parcel, pool: &mut PoolWriter, n: &ViewNode, sanitize_on_write: bool, will_write_children: bool, extras: &dyn Fn(Handle) -> Option<Bundle>) -> i32 {
    let mut flags = n.flags & !FLAGS_ALL_CONTROL;
    let mut af = 0;
    if n.id != NO_ID {
        flags |= FLAGS_HAS_ID;
    }
    if (n.x & !0x7fff) != 0 || (n.y & !0x7fff) != 0 || (n.width & !0x7fff) != 0 || (n.height & !0x7fff) != 0 {
        flags |= FLAGS_HAS_LARGE_COORDS;
    }
    if n.scroll_x != 0 || n.scroll_y != 0 {
        flags |= FLAGS_HAS_SCROLL;
    }
    if n.matrix.is_some() {
        flags |= FLAGS_HAS_MATRIX;
    }
    if n.elevation != 0.0 {
        flags |= FLAGS_HAS_ELEVATION;
    }
    if n.alpha != 1.0 {
        flags |= FLAGS_HAS_ALPHA;
    }
    if n.content_description.is_some() {
        flags |= FLAGS_HAS_CONTENT_DESCRIPTION;
    }
    if let Some(t) = &n.text {
        flags |= FLAGS_HAS_TEXT;
        if t.complex.is_some() {
            flags |= FLAGS_HAS_COMPLEX_TEXT;
        }
    }
    if n.input_type != 0 {
        flags |= FLAGS_HAS_INPUT_TYPE;
    }
    if n.web_scheme.is_some() {
        flags |= FLAGS_HAS_URL_SCHEME;
    }
    if n.web_domain.is_some() {
        flags |= FLAGS_HAS_URL_DOMAIN;
    }
    if n.locale_tags.is_some() {
        flags |= FLAGS_HAS_LOCALE_LIST;
    }
    if n.receive_content_mime_types.is_some() {
        flags |= FLAGS_HAS_MIME_TYPES;
    }
    let extras_bundle = n.extras.and_then(extras);
    if extras_bundle.is_some() {
        flags |= FLAGS_HAS_EXTRAS;
    }
    if !n.children.is_empty() && will_write_children {
        flags |= FLAGS_HAS_CHILDREN;
    }
    if let Some(id) = &n.autofill_id {
        af |= AF_VIEW_ID;
        if matches!(id.virtual_id, Some(Virtual::Int(_))) {
            af |= AF_VIRTUAL_VIEW_ID;
        }
        if id.session_id.is_some() {
            af |= AF_SESSION_ID;
        }
    }
    if n.autofill_value.is_some() {
        af |= AF_VALUE;
    }
    if n.autofill_type != AUTOFILL_TYPE_NONE {
        af |= AF_TYPE;
    }
    if n.autofill_hints.is_some() {
        af |= AF_HINTS;
    }
    if n.autofill_options.is_some() {
        af |= AF_OPTIONS;
    }
    if n.html_info.is_some() {
        af |= AF_HTML_INFO;
    }
    if n.min_ems > -1 {
        af |= AF_MIN_EMS;
    }
    if n.max_ems > -1 {
        af |= AF_MAX_EMS;
    }
    if n.max_length > -1 {
        af |= AF_MAX_LENGTH;
    }
    if n.text_id_entry.is_some() {
        af |= AF_TEXT_ID_ENTRY;
    }
    if n.hint_id_entry.is_some() {
        af |= AF_HINT_ID_ENTRY;
    }
    pool.write(out, n.class_name.as_deref());
    let mut written = flags;
    if af != 0 && (n.sanitized || !sanitize_on_write) {
        written &= !0x200; // FLAGS_CHECKED: removed from a sanitized autofill request
    }
    out.write_i32(written);
    out.write_i32(af);
    if flags & FLAGS_HAS_ID != 0 {
        out.write_i32(n.id);
        if n.id != NO_ID {
            pool.write(out, n.id_entry.as_deref());
            if n.id_entry.is_some() {
                pool.write(out, n.id_type.as_deref());
                pool.write(out, n.id_package.as_deref());
            }
        }
    }
    let mut write_sensitive = true;
    if af != 0 {
        out.write_i32(n.sanitized as i32);
        out.write_i32(n.is_credential as i32);
        out.write_i32(n.important_for_autofill);
        write_sensitive = n.sanitized || !sanitize_on_write;
        if af & AF_VIEW_ID != 0 {
            let id = n.autofill_id.as_ref().unwrap();
            out.write_i32(id.view_id);
            if af & AF_VIRTUAL_VIEW_ID != 0 {
                if let Some(Virtual::Int(v)) = id.virtual_id {
                    out.write_i32(v);
                }
            }
            if af & AF_SESSION_ID != 0 {
                out.write_i32(id.session_id.unwrap());
            }
        }
        if af & AF_TYPE != 0 {
            out.write_i32(n.autofill_type);
        }
        if af & AF_HINTS != 0 {
            out.write_i32(n.autofill_hints.as_ref().unwrap().len() as i32);
            for h in n.autofill_hints.as_ref().unwrap() {
                out.write_string16(h.as_deref());
            }
        }
        if af & AF_VALUE != 0 {
            write_value_parcelable(out, if write_sensitive { n.autofill_value.as_ref() } else { None });
        }
        if af & AF_OPTIONS != 0 {
            write_cs_array(out, n.autofill_options.as_ref().unwrap());
        }
        if af & AF_HTML_INFO != 0 {
            let h = n.html_info.as_ref().unwrap();
            out.write_string16(Some(HTML_INFO_CLASS));
            out.write_string16(Some(&h.tag));
            let names: Vec<Option<String>> = h.attributes.iter().map(|a| Some(a.0.clone())).collect();
            let values: Vec<Option<String>> = h.attributes.iter().map(|a| Some(a.1.clone())).collect();
            out.write_string_array(Some(&names));
            out.write_string_array(Some(&values));
        }
        if af & AF_MIN_EMS != 0 {
            out.write_i32(n.min_ems);
        }
        if af & AF_MAX_EMS != 0 {
            out.write_i32(n.max_ems);
        }
        if af & AF_MAX_LENGTH != 0 {
            out.write_i32(n.max_length);
        }
        if af & AF_TEXT_ID_ENTRY != 0 {
            pool.write(out, n.text_id_entry.as_deref());
        }
        if af & AF_HINT_ID_ENTRY != 0 {
            pool.write(out, n.hint_id_entry.as_deref());
        }
    }
    if flags & FLAGS_HAS_LARGE_COORDS != 0 {
        out.write_i32(n.x);
        out.write_i32(n.y);
        out.write_i32(n.width);
        out.write_i32(n.height);
    } else {
        out.write_i32((n.y << 16) | n.x);
        out.write_i32((n.height << 16) | n.width);
    }
    if flags & FLAGS_HAS_SCROLL != 0 {
        out.write_i32(n.scroll_x);
        out.write_i32(n.scroll_y);
    }
    if let Some(m) = &n.matrix {
        write_f32_array(out, Some(m));
    }
    if flags & FLAGS_HAS_ELEVATION != 0 {
        out.write_f32(n.elevation);
    }
    if flags & FLAGS_HAS_ALPHA != 0 {
        out.write_f32(n.alpha);
    }
    if flags & FLAGS_HAS_CONTENT_DESCRIPTION != 0 {
        write_text(out, n.content_description.as_deref());
    }
    if let Some(t) = &n.text {
        let txt = if write_sensitive { t.text.as_ref().map(|s| s.expose()) } else { Some("") };
        write_text(out, txt);
        out.write_f32(t.size);
        out.write_i32(t.style);
        out.write_i32(t.color);
        if let Some(c) = &t.complex {
            out.write_i32(c.background_color);
            out.write_i32(c.selection_start);
            out.write_i32(c.selection_end);
            out.write_i32_array(c.line_char_offsets.as_deref());
            out.write_i32_array(c.line_baselines.as_deref());
            out.write_string16(c.hint.as_deref());
        }
    }
    if flags & FLAGS_HAS_INPUT_TYPE != 0 {
        out.write_i32(n.input_type);
    }
    if flags & FLAGS_HAS_URL_SCHEME != 0 {
        out.write_string16(n.web_scheme.as_deref());
    }
    if flags & FLAGS_HAS_URL_DOMAIN != 0 {
        out.write_string16(n.web_domain.as_deref());
    }
    if let Some(l) = &n.locale_tags {
        out.write_string16(Some(LOCALE_LIST_CLASS));
        out.write_string8(Some(l));
    }
    if let Some(m) = &n.receive_content_mime_types {
        out.write_string_array(Some(m));
    }
    if let Some(b) = &extras_bundle {
        b.write_to_parcel(out);
    }
    out.write_i32(0); // mGetCredentialRequest (typed object): not forwarded
    out.write_i32(0); // mGetCredentialResultReceiver
    flags
}

fn write_view(out: &mut Parcel, pool: &mut PoolWriter, n: &ViewNode, sanitize: bool, extras: &dyn Fn(Handle) -> Option<Bundle>) {
    out.write_i32(VALIDATE_VIEW_TOKEN);
    let flags = write_view_self(out, pool, n, sanitize, true, extras);
    if flags & FLAGS_HAS_CHILDREN != 0 {
        out.write_i32(n.children.len() as i32);
        for c in &n.children {
            write_view(out, pool, c, sanitize, extras);
        }
    }
}

/// The `ParcelTransferWriter` reply for a whole structure.
pub fn write_transfer(s: &Structure, sanitize: bool, extras: &dyn Fn(Handle) -> Option<Bundle>) -> Parcel {
    let mut out = Parcel::new();
    out.write_i32(s.flags);
    out.write_i32(s.autofill_flags);
    out.write_i64(s.acquisition_start_ms);
    out.write_i64(s.acquisition_end_ms);
    out.write_i32(s.windows.len() as i32);
    if s.windows.is_empty() {
        return out;
    }
    let mut pool = PoolWriter::new(&mut out);
    for w in &s.windows {
        out.write_i32(VALIDATE_WINDOW_TOKEN);
        out.write_i32(w.x);
        out.write_i32(w.y);
        out.write_i32(w.width);
        out.write_i32(w.height);
        write_text(&mut out, w.title.as_deref());
        out.write_i32(w.display_id);
        write_view(&mut out, &mut pool, &w.root, sanitize, extras);
    }
    pool.finish(&mut out);
    out
}

/// `AssistStructure.writeToParcel` (the body, after the class name or typed marker): task, activity, home flag, channel.
pub fn write_structure_ref(p: &mut Parcel, s: &Structure, channel: &SpIBinder) {
    p.write_i32(s.task_id);
    match &s.activity {
        Some((pkg, cls)) => ComponentName::new(pkg, cls).write_to_parcel(p),
        None => p.write_string16(None),
    }
    p.write_i32(s.is_home as i32);
    p.write_strong_binder(Some(channel));
}

/// The binder an autofill service pulls our structure from.
pub struct StructureChannel {
    structure: Arc<Structure>,
    sanitize: bool,
    extras: Arc<dyn Fn(Handle) -> Option<Bundle> + Send + Sync>,
}

impl StructureChannel {
    pub fn new(structure: Arc<Structure>, sanitize: bool, extras: Arc<dyn Fn(Handle) -> Option<Bundle> + Send + Sync>) -> SpIBinder {
        SpIBinder::new_local(StructureChannel { structure, sanitize, extras })
    }
}

impl Remotable for StructureChannel {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if code != TRANSACTION_XFER {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        // a token is only for continuation of a partial transfer, which we never start: "the end of the data"
        if let Ok(Some(_)) = data.read_strong_binder() {
            return OK;
        }
        let extras = self.extras.clone();
        let p = write_transfer(&self.structure, self.sanitize, &move |h| extras(h));
        reply.append_from(&p, 0, p.data_size()).map(|_| OK).unwrap_or(BAD_VALUE)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the reader
// ---------------------------------------------------------------------------------------------------------------

/// The head of an `AssistStructure` parcel.
pub struct StructureHeader {
    pub task_id: i32,
    pub activity: Option<(String, String)>,
    pub is_home: bool,
    pub channel: SpIBinder,
}

/// `new AssistStructure(Parcel)`.
pub fn read_structure_ref(p: &mut Parcel) -> PResult<StructureHeader> {
    let task_id = p.read_i32()?;
    let activity = match p.read_string16()? {
        None => None,
        Some(pkg) => Some((pkg, p.read_str16()?)),
    };
    let is_home = p.read_i32()? == 1;
    let channel = p.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
    Ok(StructureHeader { task_id, activity, is_home, channel })
}

struct Reader<'a> {
    channel: &'a SpIBinder,
    cur: Parcel,
    strings: Vec<Option<String>>,
    store: &'a mut dyn HandleStore,
    views: usize,
}

const MAX_VIEWS: usize = 20_000;
const MAX_DEPTH: usize = 128;

impl<'a> Reader<'a> {
    fn fetch(&mut self, token: Option<&SpIBinder>) -> PResult<()> {
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR);
        data.write_strong_binder(token);
        self.cur = self.channel.transact(TRANSACTION_XFER, &data, 0)?;
        Ok(())
    }
    fn new_pool(&mut self) -> PResult<()> {
        let n = self.cur.read_i32()?;
        if n < 0 || n as usize > self.cur.data_avail() {
            return Err(BAD_VALUE);
        }
        self.strings = vec![None; n as usize];
        Ok(())
    }
    fn pooled(&mut self) -> PResult<Option<String>> {
        let idx = self.cur.read_i32()?;
        if idx >= 0 {
            self.strings.get(idx as usize).cloned().ok_or(BAD_VALUE)
        } else {
            let i = (-idx - 1) as usize;
            let s = self.cur.read_string16()?;
            if i >= self.strings.len() {
                return Err(BAD_VALUE);
            }
            self.strings[i] = s.clone();
            Ok(s)
        }
    }
    /// `ParcelTransferReader.readParcel`: validates the token, or follows the continuation.
    fn token(&mut self, expect: i32) -> PResult<()> {
        let t = self.cur.read_i32()?;
        if t != 0 {
            return if t == expect { Ok(()) } else { Err(BAD_VALUE) };
        }
        let tok = self.cur.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
        self.fetch(Some(&tok))?;
        self.new_pool()?;
        self.cur.read_i32()?;
        Ok(())
    }
}

/// Pulls the whole structure from the app's channel.
pub fn pull(h: &StructureHeader, store: &mut dyn HandleStore) -> PResult<Structure> {
    let mut r = Reader { channel: &h.channel, cur: Parcel::new(), strings: Vec::new(), store, views: 0 };
    r.fetch(None)?;
    let mut s = Structure { task_id: h.task_id, activity: h.activity.clone(), is_home: h.is_home, ..Default::default() };
    s.flags = r.cur.read_i32()?;
    s.autofill_flags = r.cur.read_i32()?;
    s.acquisition_start_ms = r.cur.read_i64()?;
    s.acquisition_end_ms = r.cur.read_i64()?;
    let n = r.cur.read_i32()?;
    if n > 0 {
        if n > 64 {
            return Err(BAD_VALUE);
        }
        r.new_pool()?;
        for _ in 0..n {
            r.token(VALIDATE_WINDOW_TOKEN)?;
            let (x, y, width, height) = (r.cur.read_i32()?, r.cur.read_i32()?, r.cur.read_i32()?, r.cur.read_i32()?);
            let title = read_text(&mut r.cur)?;
            let display_id = r.cur.read_i32()?;
            let root = read_view(&mut r, 0)?;
            s.windows.push(WindowNode { x, y, width, height, title, display_id, root });
        }
    }
    Ok(s)
}

fn read_view(r: &mut Reader, depth: usize) -> PResult<ViewNode> {
    if depth > MAX_DEPTH {
        return Err(BAD_VALUE);
    }
    r.views += 1;
    if r.views > MAX_VIEWS {
        return Err(BAD_VALUE);
    }
    r.token(VALIDATE_VIEW_TOKEN)?;
    let mut n = ViewNode { class_name: r.pooled()?, ..Default::default() };
    let flags = r.cur.read_i32()?;
    let af = r.cur.read_i32()?;
    n.flags = flags;
    if flags & FLAGS_HAS_ID != 0 {
        n.id = r.cur.read_i32()?;
        if n.id != NO_ID {
            n.id_entry = r.pooled()?;
            if n.id_entry.is_some() {
                n.id_type = r.pooled()?;
                n.id_package = r.pooled()?;
            }
        }
    }
    if af != 0 {
        n.sanitized = r.cur.read_i32()? == 1;
        n.is_credential = r.cur.read_i32()? == 1;
        n.important_for_autofill = r.cur.read_i32()?;
        if af & AF_VIEW_ID != 0 {
            let vid = r.cur.read_i32()?;
            let mut id = AutofillId::view(vid);
            if af & AF_VIRTUAL_VIEW_ID != 0 {
                id.virtual_id = Some(Virtual::Int(r.cur.read_i32()?));
            }
            if af & AF_SESSION_ID != 0 {
                id.session_id = Some(r.cur.read_i32()?);
            }
            n.autofill_id = Some(id);
        }
        if af & AF_TYPE != 0 {
            n.autofill_type = r.cur.read_i32()?;
        }
        if af & AF_HINTS != 0 {
            n.autofill_hints = r.cur.read_string_array()?;
        }
        if af & AF_VALUE != 0 {
            n.autofill_value = read_value_parcelable(&mut r.cur)?;
        }
        if af & AF_OPTIONS != 0 {
            n.autofill_options = read_cs_array(&mut r.cur)?;
        }
        if af & AF_HTML_INFO != 0 {
            if r.cur.read_string16()?.is_some() {
                let tag = r.cur.read_string16()?.unwrap_or_default();
                let names = r.cur.read_string_array()?.unwrap_or_default();
                let values = r.cur.read_string_array()?.unwrap_or_default();
                let attributes = names.into_iter().zip(values).map(|(a, b)| (a.unwrap_or_default(), b.unwrap_or_default())).collect();
                n.html_info = Some(HtmlInfo { tag, attributes });
            }
        }
        if af & AF_MIN_EMS != 0 {
            n.min_ems = r.cur.read_i32()?;
        }
        if af & AF_MAX_EMS != 0 {
            n.max_ems = r.cur.read_i32()?;
        }
        if af & AF_MAX_LENGTH != 0 {
            n.max_length = r.cur.read_i32()?;
        }
        if af & AF_TEXT_ID_ENTRY != 0 {
            n.text_id_entry = r.pooled()?;
        }
        if af & AF_HINT_ID_ENTRY != 0 {
            n.hint_id_entry = r.pooled()?;
        }
    }
    if flags & FLAGS_HAS_LARGE_COORDS != 0 {
        n.x = r.cur.read_i32()?;
        n.y = r.cur.read_i32()?;
        n.width = r.cur.read_i32()?;
        n.height = r.cur.read_i32()?;
    } else {
        let v = r.cur.read_i32()?;
        n.x = v & 0x7fff;
        n.y = (v >> 16) & 0x7fff;
        let v = r.cur.read_i32()?;
        n.width = v & 0x7fff;
        n.height = (v >> 16) & 0x7fff;
    }
    if flags & FLAGS_HAS_SCROLL != 0 {
        n.scroll_x = r.cur.read_i32()?;
        n.scroll_y = r.cur.read_i32()?;
    }
    if flags & FLAGS_HAS_MATRIX != 0 {
        let v = read_f32_array(&mut r.cur)?.ok_or(UNEXPECTED_NULL)?;
        if v.len() != 9 {
            return Err(BAD_VALUE);
        }
        let mut m = [0f32; 9];
        m.copy_from_slice(&v);
        n.matrix = Some(m);
    }
    if flags & FLAGS_HAS_ELEVATION != 0 {
        n.elevation = r.cur.read_f32()?;
    }
    if flags & FLAGS_HAS_ALPHA != 0 {
        n.alpha = r.cur.read_f32()?;
    }
    if flags & FLAGS_HAS_CONTENT_DESCRIPTION != 0 {
        n.content_description = read_text(&mut r.cur)?;
    }
    if flags & FLAGS_HAS_TEXT != 0 {
        let text = read_text(&mut r.cur)?.map(Secret::new);
        let size = r.cur.read_f32()?;
        let style = r.cur.read_i32()?;
        let color = r.cur.read_i32()?;
        let complex = if flags & FLAGS_HAS_COMPLEX_TEXT != 0 {
            Some(ComplexText {
                background_color: r.cur.read_i32()?,
                selection_start: r.cur.read_i32()?,
                selection_end: r.cur.read_i32()?,
                line_char_offsets: r.cur.read_i32_array()?,
                line_baselines: r.cur.read_i32_array()?,
                hint: r.cur.read_string16()?,
            })
        } else {
            None
        };
        n.text = Some(NodeText { text, size, style, color, complex });
    }
    if flags & FLAGS_HAS_INPUT_TYPE != 0 {
        n.input_type = r.cur.read_i32()?;
    }
    if flags & FLAGS_HAS_URL_SCHEME != 0 {
        n.web_scheme = r.cur.read_string16()?;
    }
    if flags & FLAGS_HAS_URL_DOMAIN != 0 {
        n.web_domain = r.cur.read_string16()?;
    }
    if flags & FLAGS_HAS_LOCALE_LIST != 0 {
        if r.cur.read_string16()?.is_some() {
            n.locale_tags = r.cur.read_string8()?;
        }
    }
    if flags & FLAGS_HAS_MIME_TYPES != 0 {
        n.receive_content_mime_types = r.cur.read_string_array()?;
    }
    if flags & FLAGS_HAS_EXTRAS != 0 {
        if let Some(b) = Bundle::read_nullable(&mut r.cur).map_err(|_| BAD_VALUE)? {
            n.extras = Some(r.store.put_bundle(b));
        }
    }
    // mGetCredentialRequest: only a null one can be skipped; mGetCredentialResultReceiver: a binder
    if r.cur.read_i32()? != 0 {
        return Err(BAD_TYPE);
    }
    if r.cur.read_i32()? != 0 {
        r.cur.read_strong_binder()?;
    }
    if flags & FLAGS_HAS_CHILDREN != 0 {
        let c = r.cur.read_i32()?;
        if c < 0 || c as usize > MAX_VIEWS {
            return Err(BAD_VALUE);
        }
        for _ in 0..c {
            let child = read_view(r, depth + 1)?;
            n.children.push(child);
        }
    }
    Ok(n)
}
