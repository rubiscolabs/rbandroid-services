//! `android.app.slice.Slice` (inline suggestions, credential entries): parsed into a tree, text extracted.
//!
//! Wire (`app/slice/Slice.java`, `SliceItem.java`, `SliceSpec.java`):
//! `Slice` = `String[] hints, typedArray(SliceItem) items, Uri, typed SliceSpec(String type, int revision)`;
//! `SliceItem` = `String[] hints, String format, String subtype`, then by format: `slice` a Slice, `text` a `CharSequence`,
//! `image` an `Icon`, `action` a `PendingIntent` (binder) and a Slice, `int`, `long`, `remote_input` (not supported), `bundle`.

use rbabi_intent::{Bundle, Uri};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};
use rbsvc_ime::wire::{read_text, write_text};

use crate::remoteviews::skip_icon;

#[derive(Clone, Debug)]
pub enum SliceValue {
    Slice(Box<SliceTree>),
    Text(String),
    Image,
    Action { intent: Option<SpIBinder>, slice: Box<SliceTree> },
    Int(i32),
    Long(i64),
    Bundle(Bundle),
}

#[derive(Clone, Debug)]
pub struct SliceItem {
    pub hints: Vec<String>,
    pub format: String,
    pub subtype: Option<String>,
    pub value: SliceValue,
}

#[derive(Clone, Debug, Default)]
pub struct SliceTree {
    pub hints: Vec<String>,
    pub items: Vec<SliceItem>,
    pub uri: Option<String>,
    pub spec: Option<(String, i32)>,
}

const MAX_DEPTH: usize = 12;

fn read_hints(p: &mut Parcel) -> PResult<Vec<String>> {
    Ok(p.read_string_array()?.unwrap_or_default().into_iter().flatten().collect())
}

pub fn read_slice(p: &mut Parcel) -> PResult<SliceTree> {
    read_slice_at(p, 0)
}

fn read_slice_at(p: &mut Parcel, depth: usize) -> PResult<SliceTree> {
    if depth > MAX_DEPTH {
        return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
    }
    let hints = read_hints(p)?;
    let n = p.read_i32()?;
    let mut items = Vec::new();
    if n >= 0 {
        if n as usize > p.data_avail() / 4 {
            return Err(NOT_ENOUGH_DATA);
        }
        for _ in 0..n {
            if p.read_i32()? == 0 {
                return Err(UNEXPECTED_NULL);
            }
            items.push(read_item(p, depth)?);
        }
    }
    let uri = Uri::read_from_parcel(p).ok().map(|u| u.to_string());
    let spec = if p.read_i32()? != 0 { Some((p.read_string16()?.unwrap_or_default(), p.read_i32()?)) } else { None };
    Ok(SliceTree { hints, items, uri, spec })
}

fn read_item(p: &mut Parcel, depth: usize) -> PResult<SliceItem> {
    let hints = read_hints(p)?;
    let format = p.read_string16()?.unwrap_or_default();
    let subtype = p.read_string16()?;
    let base = format.split('/').next().unwrap_or("");
    let value = match base {
        "slice" => SliceValue::Slice(Box::new(read_slice_at(p, depth + 1)?)),
        "text" => SliceValue::Text(read_text(p)?.unwrap_or_default()),
        "image" => {
            skip_icon(p)?;
            SliceValue::Image
        }
        "action" => {
            let b = p.read_strong_binder()?;
            SliceValue::Action { intent: b, slice: Box::new(read_slice_at(p, depth + 1)?) }
        }
        "int" => SliceValue::Int(p.read_i32()?),
        "long" => SliceValue::Long(p.read_i64()?),
        "bundle" => SliceValue::Bundle(Bundle::read_from_parcel(p)?),
        _ => return Err(BAD_TYPE),
    };
    Ok(SliceItem { hints, format, subtype, value })
}

impl SliceTree {
    /// Every text of the tree, in order, with the subtype of the item that holds it.
    pub fn texts(&self) -> Vec<(Option<String>, String)> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }
    fn collect(&self, out: &mut Vec<(Option<String>, String)>) {
        for i in &self.items {
            match &i.value {
                SliceValue::Text(t) if !t.is_empty() => out.push((i.subtype.clone(), t.clone())),
                SliceValue::Slice(s) => s.collect(out),
                SliceValue::Action { slice, .. } => slice.collect(out),
                _ => {}
            }
        }
    }
    /// Every non-empty text of the tree with its item's hints and subtype, in order.
    pub fn text_items(&self) -> Vec<(Vec<String>, Option<String>, String)> {
        let mut out = Vec::new();
        self.collect_items(&mut out);
        out
    }
    fn collect_items(&self, out: &mut Vec<(Vec<String>, Option<String>, String)>) {
        for i in &self.items {
            match &i.value {
                SliceValue::Text(t) if !t.is_empty() => out.push((i.hints.clone(), i.subtype.clone(), t.clone())),
                SliceValue::Slice(s) => s.collect_items(out),
                SliceValue::Action { slice, .. } => slice.collect_items(out),
                _ => {}
            }
        }
    }
    /// The first action's binder (the entry's `PendingIntent`).
    pub fn first_action(&self) -> Option<SpIBinder> {
        for i in &self.items {
            match &i.value {
                SliceValue::Action { intent: Some(b), .. } => return Some(b.clone()),
                SliceValue::Action { slice, .. } => {
                    if let Some(b) = slice.first_action() {
                        return Some(b);
                    }
                }
                SliceValue::Slice(s) => {
                    if let Some(b) = s.first_action() {
                        return Some(b);
                    }
                }
                _ => {}
            }
        }
        None
    }
    pub fn text_with_subtype(&self, subtype: &str) -> Option<String> {
        self.texts().into_iter().find(|(s, _)| s.as_deref() == Some(subtype)).map(|(_, t)| t)
    }
}

/// `Slice.writeToParcel` for a flat slice of `(subtype, text)` items (what the test fixtures and the inline renderer need).
pub fn write_text_slice(p: &mut Parcel, hints: &[&str], texts: &[(&str, &str)]) {
    let h: Vec<Option<String>> = hints.iter().map(|s| Some(s.to_string())).collect();
    p.write_string_array(Some(&h));
    p.write_i32(texts.len() as i32);
    for (sub, t) in texts {
        p.write_i32(1);
        p.write_string_array(Some(&[]));
        p.write_string16(Some("text"));
        p.write_string16(if sub.is_empty() { None } else { Some(sub) });
        write_text(p, Some(t));
    }
    // Uri.EMPTY: StringUri("")
    p.write_i32(1);
    p.write_string8(Some(""));
    p.write_i32(1); // SliceSpec
    p.write_string16(Some("androidx.autofill.slices.INLINE_CONTENT"));
    p.write_i32(1);
}

/// `Parcel.readParcelable(InlinePresentation.class)`: class name, then `byte flg, typed Slice, typed InlinePresentationSpec`.
pub fn read_inline_presentation_parcelable(p: &mut Parcel) -> PResult<Option<SliceTree>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(_) => read_inline_presentation_body(p).map(Some),
    }
}

/// `createTypedArrayList(InlinePresentation.CREATOR)` element.
pub fn read_inline_presentation_typed(p: &mut Parcel) -> PResult<Option<SliceTree>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    read_inline_presentation_body(p).map(Some)
}

fn read_inline_presentation_body(p: &mut Parcel) -> PResult<SliceTree> {
    let _flg = p.read_i8()?;
    let slice = if p.read_i32()? != 0 { read_slice(p)? } else { SliceTree::default() };
    if p.read_i32()? != 0 {
        // InlinePresentationSpec: Size min, Size max (width, height), Bundle style
        for _ in 0..4 {
            p.read_i32()?;
        }
        Bundle::read_nullable(p).map_err(|_| BAD_VALUE)?;
    }
    Ok(slice)
}
