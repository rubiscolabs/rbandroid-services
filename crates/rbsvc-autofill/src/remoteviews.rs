//! A reader of `android.widget.RemoteViews` that only finds the text a presentation shows.
//!
//! The autofill service describes each dataset with a `RemoteViews` (the menu presentation). We never inflate it: the shell
//! shows the row. But to read the rest of the `FillResponse` the parser has to get past it, so every action of
//! `RemoteViews.writeToParcel` that a presentation can hold is walked (layouts of `RemoteViews.java`, one `writeToParcel` per
//! action) and the text set by `setText` is collected. A bitmap in the cache, an action we do not know, or a collection adapter
//! makes the walk fail with `BAD_TYPE`: the caller then drops the response (documented limit).

use rbabi_intent::{Bundle, Intent, Uri};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};
use rbsvc_ime::wire::{read_blob, read_text};

thread_local! {
    static WHY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Records where a reader gave up (`file:line`) and returns `BAD_TYPE`; [`why`] tells the service log.
pub fn bad(at: &str) -> i32 {
    WHY.with(|w| *w.borrow_mut() = at.to_string());
    BAD_TYPE
}

/// As [`bad`], for `BAD_VALUE`.
pub fn bad_value(at: &str) -> i32 {
    WHY.with(|w| *w.borrow_mut() = at.to_string());
    BAD_VALUE
}

/// Where the last reader of this thread gave up.
pub fn why() -> String {
    WHY.with(|w| w.borrow().clone())
}

pub const CLASS: &str = "android.widget.RemoteViews";
const MAX_DEPTH: usize = 10;

/// What a presentation shows, in the order the actions set it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Presented {
    pub texts: Vec<String>,
}

impl Presented {
    pub fn label(&self) -> Option<String> {
        self.texts.first().cloned()
    }
    pub fn sublabel(&self) -> Option<String> {
        self.texts.get(1).cloned()
    }
}

fn skip_ints(p: &mut Parcel, n: usize) -> PResult<()> {
    for _ in 0..n {
        p.read_i32()?;
    }
    Ok(())
}

fn skip_typed<T: Parcelable>(p: &mut Parcel) -> PResult<()> {
    if p.read_i32()? != 0 {
        T::read_from_parcel(p)?;
    }
    Ok(())
}

/// `android.content.res.ColorStateList.writeToParcel`.
fn skip_color_state_list(p: &mut Parcel) -> PResult<()> {
    let n = p.read_i32()?;
    if n < 0 || n as usize > p.data_avail() / 4 {
        return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
    }
    for _ in 0..n {
        p.read_i32_array()?;
    }
    p.read_i32_array()?;
    Ok(())
}

/// `android.graphics.drawable.Icon.writeToParcel` (bitmaps need an ashmem fd: not supported).
pub fn skip_icon(p: &mut Parcel) -> PResult<()> {
    let ty = p.read_i32()?;
    match ty {
        1 | 5 => skip_bitmap(p)?,
        2 => {
            p.read_string16()?; // resource package
            p.read_i32()?; // resource id
            p.read_i32()?; // useMonochrome (Android 16 QPR2: `Icon.writeToParcel`)
            p.read_i32()?; // insetScale (float)
        }
        3 => {
            p.read_i32()?; // data length
            read_blob(p)?;
        }
        4 | 6 => {
            p.read_string16()?;
        }
        _ => return Err(crate::remoteviews::bad("remoteviews.rs:74")),
    }
    if p.read_i32()? != 0 {
        skip_color_state_list(p)?;
    }
    p.read_i32()?; // blend mode
    Ok(())
}

/// `Bitmap.writeToParcel` (`Bitmap_writeToParcel`, `Bitmap.cpp`): mutable, color type, alpha type, the serialized color space, size,
/// row bytes, density, source id and parcel id, then the pixels as a blob: `0` in place (a byte array) or `1` ashmem/memfd (size and a
/// `ParcelFileDescriptor`). The pixels are never needed (the shell draws the presentation's text only), so they are read past, and an
/// ashmem blob's descriptor is closed at once.
pub fn skip_bitmap(p: &mut Parcel) -> PResult<()> {
    skip_ints(p, 3)?; // mutable, color type, alpha type
    p.read_byte_array()?; // color space
    skip_ints(p, 4)?; // width, height, row bytes, density
    p.read_i64()?; // source id
    p.read_i64()?; // parcel id
    match p.read_i32()? {
        0 => {
            p.read_byte_array()?;
        }
        1 => {
            p.read_i32()?; // size
            rbaidl::rt::read_pfd(p)?;
        }
        _ => return Err(crate::remoteviews::bad("remoteviews.rs:skip_bitmap")),
    }
    // the word the native writer leaves after a bitmap (seen on a real Android 16 QPR2 parcel, `Bitmap.cpp` of our tree ends at the
    // blob): 0 = no gain map
    if p.read_i32()? != 0 {
        return Err(crate::remoteviews::bad("remoteviews.rs:skip_bitmap gain map"));
    }
    Ok(())
}

/// `RemoteResponse.writeToParcel`.
fn skip_response(p: &mut Parcel) -> PResult<()> {
    p.read_strong_binder()?; // PendingIntent.writePendingIntentOrNullToParcel
    if p.read_bool()? {
        skip_typed::<Intent>(p)?;
    }
    p.read_i32()?; // interaction type
    p.read_i32_array()?;
    let n = p.read_i32()?; // writeStringList
    for _ in 0..n.max(0) {
        p.read_string16()?;
    }
    Ok(())
}

fn skip_reflection_value(p: &mut Parcel, ty: i32, texts: &mut Vec<String>, set_text: bool) -> PResult<()> {
    match ty {
        1..=4 | 6 | 8 | 17 => {
            p.read_i32()?;
        }
        5 | 7 => {
            p.read_i64()?;
        }
        9 => {
            p.read_string8()?;
        }
        10 => {
            let t = read_text(p)?;
            if set_text {
                if let Some(t) = t {
                    if !t.is_empty() {
                        texts.push(t);
                    }
                }
            }
        }
        11 => skip_typed::<Uri>(p)?,
        13 => {
            Bundle::read_nullable(p).map_err(|_| BAD_VALUE)?;
        }
        14 => skip_typed::<Intent>(p)?,
        15 => {
            if p.read_i32()? != 0 {
                skip_color_state_list(p)?;
            }
        }
        16 => {
            if p.read_i32()? != 0 {
                skip_icon(p)?;
            }
        }
        18 | 19 => {
            if p.read_i32()? != 0 {
                p.read_i64()?;
                p.read_i32()?;
            }
        }
        _ => return Err(crate::remoteviews::bad("remoteviews.rs:140")), // 12 = bitmap: ashmem
    }
    Ok(())
}

fn skip_action(p: &mut Parcel, texts: &mut Vec<String>, depth: usize) -> PResult<()> {
    let tag = p.read_i32()?;
    match tag {
        1 | 29 => {
            p.read_i32()?;
            skip_response(p)?;
        }
        2 => {
            p.read_i32()?; // view id
            let method = p.read_string8()?;
            let ty = p.read_i32()?;
            skip_reflection_value(p, ty, texts, method.as_deref() == Some("setText"))?;
        }
        3 => skip_ints(p, 4)?,
        4 => {
            skip_ints(p, 3)?;
            skip_remote_views(p, false, texts, depth + 1)?;
        }
        5 => {
            p.read_i32()?;
            p.read_bool()?;
        }
        6 | 7 => skip_ints(p, 2)?,
        8 | 34 => {
            p.read_i32()?;
            p.read_strong_binder()?;
        }
        10 => {
            p.read_i32()?;
            skip_typed::<Intent>(p)?;
        }
        11 => {
            p.read_i32()?;
            p.read_i32()?;
            let icons = p.read_i32()?;
            for _ in 0..4 {
                if icons != 0 {
                    // writeTypedObject(Icon)
                    if p.read_i32()? != 0 {
                        skip_icon(p)?;
                    }
                } else {
                    p.read_i32()?;
                }
            }
        }
        12 => {
            p.read_i32()?;
            p.read_string8()?;
            p.read_i32()?;
        }
        13 => skip_ints(p, 3)?,
        14 => skip_ints(p, 5)?,
        19 => skip_ints(p, 4)?,
        21 => {
            p.read_i32()?;
            if p.read_string16()?.is_some() {
                skip_color_state_list(p)?;
            }
        }
        22 | 28 => skip_ints(p, 3)?,
        23 => skip_ints(p, 1)?,
        24 | 32 => {
            p.read_i32()?;
            p.read_string8()?;
            p.read_i32()?;
            skip_ints(p, 2)?;
        }
        25 => {
            p.read_i32()?;
            p.read_string8()?;
            p.read_i32()?;
            p.read_f32()?;
            p.read_i32()?;
        }
        26 => {
            p.read_i32()?;
            p.read_bool()?;
        }
        27 => skip_ints(p, 2)?,
        30 => {
            p.read_i32()?;
            p.read_string8()?;
            let ty = p.read_i32()?;
            match ty {
                16 | 15 => {
                    for _ in 0..2 {
                        if p.read_i32()? != 0 {
                            if ty == 16 { skip_icon(p)? } else { skip_color_state_list(p)? }
                        }
                    }
                }
                4 => skip_ints(p, 2)?,
                _ => {}
            }
        }
        _ => return Err(crate::remoteviews::bad("remoteviews.rs:241")), // 18 (remote inputs), 31, 33, 35: not carried by autofill presentations
    }
    Ok(())
}

/// Walks one `RemoteViews` (`root`: it carries the bitmap and collection caches).
pub fn skip_remote_views(p: &mut Parcel, root: bool, texts: &mut Vec<String>, depth: usize) -> PResult<()> {
    if depth > MAX_DEPTH {
        return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
    }
    let mode = p.read_i32()?;
    if root {
        // BitmapCache: createTypedArrayList(Bitmap): `writeTypedList` (count, then a flag and the bitmap each)
        let n = p.read_i32()?;
        if n > 64 {
            return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
        }
        for _ in 0..n.max(0) {
            if p.read_i32()? != 0 {
                skip_bitmap(p)?;
            }
        }
        // RemoteCollectionCache: int N, entries
        if p.read_i32()? != 0 {
            return Err(crate::remoteviews::bad("remoteviews.rs:260"));
        }
    }
    match mode {
        0 => {
            if p.read_i32()? != 0 {
                rbabi_app::ApplicationInfo::read(p)?;
            }
            if p.read_i32()? != 0 {
                p.read_f32()?;
                p.read_f32()?;
            }
            skip_ints(p, 3)?; // layout id, view id, light background layout id
            let count = p.read_i32()?;
            if count < 0 || count as usize > 4096 {
                return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
            }
            for _ in 0..count {
                skip_action(p, texts, depth)?;
            }
        }
        2 => {
            let n = p.read_i32()?;
            if !(0..=16).contains(&n) {
                return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!())));
            }
            for _ in 0..n {
                skip_remote_views(p, false, texts, depth + 1)?;
            }
        }
        1 => {
            skip_remote_views(p, false, texts, depth + 1)?;
            skip_remote_views(p, false, texts, depth + 1)?;
        }
        _ => return Err(crate::remoteviews::bad_value(concat!(file!(), ":", line!()))),
    }
    p.read_i32()?; // apply flags
    p.read_i64()?; // provider instance id
    p.read_bool()?; // has draw instructions
    Ok(())
}

/// `Parcel.readParcelable(RemoteViews.class)`: a class name (null = null), then the views.
pub fn read_remote_views_parcelable(p: &mut Parcel) -> PResult<Option<Presented>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(_) => {
            let mut texts = Vec::new();
            skip_remote_views(p, true, &mut texts, 0)?;
            Ok(Some(Presented { texts }))
        }
    }
}

/// `Parcel.createTypedArrayList(RemoteViews.CREATOR)` element: marker then the views.
pub fn read_remote_views_typed(p: &mut Parcel) -> PResult<Option<Presented>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    let mut texts = Vec::new();
    skip_remote_views(p, true, &mut texts, 0)?;
    Ok(Some(Presented { texts }))
}

/// Builds the parcel of a simple presentation: a root `RemoteViews` of `layout_id` from `package` with `setText` actions
/// (what `RemoteViews.setTextViewText` writes); for tests and the offline provider fixtures.
pub fn write_simple(p: &mut Parcel, app_info: &rbabi_app::ApplicationInfo, layout_id: i32, texts: &[(i32, &str)]) {
    p.write_i32(0); // MODE_NORMAL
    p.write_i32(0); // bitmap cache: empty list
    p.write_i32(0); // collection cache
    p.write_i32(1); // writeTypedObject(mApplication)
    app_info.write(p);
    p.write_i32(0); // no ideal size
    p.write_i32(layout_id);
    p.write_i32(-1); // view id
    p.write_i32(0); // light background layout
    p.write_i32(texts.len() as i32);
    for (view, t) in texts {
        p.write_i32(2); // REFLECTION_ACTION_TAG
        p.write_i32(*view);
        p.write_string8(Some("setText"));
        p.write_i32(10); // CHAR_SEQUENCE
        rbsvc_ime::wire::write_text(p, Some(t));
    }
    p.write_i32(0); // apply flags
    p.write_i64(0);
    p.write_bool(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Bitmap.writeToParcel` with an in-place blob (what a small icon is), hand-built from `Bitmap_writeToParcel`.
    #[test]
    fn an_in_place_bitmap_is_read_past_and_the_next_field_follows() {
        let mut p = Parcel::new();
        for v in [0, 4, 1] {
            p.write_i32(v); // mutable, RGBA_8888, premul
        }
        p.write_byte_array(None); // no color space
        for v in [2, 2, 8, 160] {
            p.write_i32(v); // 2x2, rowBytes 8, density
        }
        p.write_i64(7);
        p.write_i64(9);
        p.write_i32(0); // BlobType::IN_PLACE
        p.write_byte_array(Some(&[0xaa; 16]));
        p.write_i32(0); // no gain map
        p.write_i32(0x1234); // whatever follows
        p.rewind();
        skip_bitmap(&mut p).unwrap();
        assert_eq!(p.read_i32().unwrap(), 0x1234);
    }
}
