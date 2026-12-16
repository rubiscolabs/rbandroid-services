//! `CharSequence` on the wire: `TextUtils.writeToParcel` / `CHAR_SEQUENCE_CREATOR`
//! (core/java/android/text/TextUtils.java:804-850 and :858-).
//!
//! ```text
//!   plain text:  int32 1, String8
//!   Spanned:     int32 0, String8 text, { int32 spanKind (1..=31), span body, int32 start, int32 end, int32 flags }*, int32 0
//! ```
//!
//! A null `CharSequence` is `1, String8(null)`. Notifications are full of styled text (`Html.fromHtml`,
//! bold senders...), so unlike `rbabi-intent` this crate keeps the spans: [`CharSeq::Styled`] carries
//! each span as its kind plus the exact body bytes, and knows the extent of every span class that has a
//! `writeToParcelInternal` we could read in the checkout (kinds 1..=21, 23, 24, 25, 27..=29, 31). Kinds 22
//! (`EasyEditSpan`: a `PendingIntent`), 26 (`AccessibilityURLSpan`) and 30 (`LineBreakConfigSpan`) are
//! refused with a typed error naming the kind instead of corrupting the stream.

use rbbinder::Parcel;
use rbbinder::status::*;

use crate::util::*;

/// One span record of a `Spanned`.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// `TextUtils.*_SPAN` id (1..=31).
    pub kind: i32,
    /// The span's `writeToParcelInternal` bytes (word aligned).
    pub body: Vec<u8>,
    pub start: i32,
    pub end: i32,
    pub flags: i32,
}

/// A `CharSequence`.
#[derive(Debug, Clone, PartialEq)]
pub enum CharSeq {
    Plain(String),
    Styled { text: String, spans: Vec<Span> },
}

impl CharSeq {
    pub fn plain(s: impl Into<String>) -> CharSeq {
        CharSeq::Plain(s.into())
    }
    /// The text without styling (`CharSequence.toString()`).
    pub fn as_str(&self) -> &str {
        match self {
            CharSeq::Plain(s) => s,
            CharSeq::Styled { text, .. } => text,
        }
    }
    pub fn to_plain_string(&self) -> String {
        self.as_str().to_string()
    }
    pub fn is_styled(&self) -> bool {
        matches!(self, CharSeq::Styled { .. })
    }
    pub fn spans(&self) -> &[Span] {
        match self {
            CharSeq::Plain(_) => &[],
            CharSeq::Styled { spans, .. } => spans,
        }
    }

    /// `TextUtils.CHAR_SEQUENCE_CREATOR.createFromParcel`: `None` when the text is null.
    pub fn read(p: &mut Parcel) -> AbiResult<Option<CharSeq>> {
        let kind = p.read_i32()?;
        let Some(text) = read_string8(p)? else { return Ok(None) };
        if kind == 1 {
            return Ok(Some(CharSeq::Plain(text)));
        }
        let mut spans = Vec::new();
        loop {
            let kind = p.read_i32()?;
            if kind == 0 {
                break;
            }
            let start = p.data_position();
            skip_span_body(p, kind)?;
            let end = p.data_position();
            let body = p.data()[start..end].to_vec();
            let s = p.read_i32()?;
            let e = p.read_i32()?;
            let f = p.read_i32()?;
            spans.push(Span { kind, body, start: s, end: e, flags: f });
            if spans.len() > 1_000_000 {
                return Err(AbiError::bad("absurd number of spans"));
            }
        }
        Ok(Some(CharSeq::Styled { text, spans }))
    }

    /// `TextUtils.writeToParcel` of a possibly null sequence.
    pub fn write(cs: Option<&CharSeq>, p: &mut Parcel) {
        match cs {
            None => {
                p.write_i32(1);
                write_string8(p, None);
            }
            Some(CharSeq::Plain(s)) => {
                p.write_i32(1);
                write_string8(p, Some(s));
            }
            Some(CharSeq::Styled { text, spans }) => {
                p.write_i32(0);
                write_string8(p, Some(text));
                for s in spans {
                    p.write_i32(s.kind);
                    p.write_bytes_padded(&s.body);
                    p.write_i32(s.start);
                    p.write_i32(s.end);
                    p.write_i32(s.flags);
                }
                p.write_i32(0);
            }
        }
    }

    /// `Parcel.readCharSequence` (null stays null) as an object-or-null.
    pub fn read_opt(p: &mut Parcel) -> AbiResult<Option<CharSeq>> {
        Self::read(p)
    }
}

impl From<&str> for CharSeq {
    fn from(s: &str) -> Self {
        CharSeq::Plain(s.to_string())
    }
}

/// `Parcel.writeCharSequenceArray`: int N (-1 null), then each `writeCharSequence`.
pub fn write_char_sequence_array(p: &mut Parcel, v: Option<&[Option<CharSeq>]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                CharSeq::write(e.as_ref(), p);
            }
        }
    }
}

/// `Parcel.readCharSequenceArray`.
pub fn read_char_sequence_array(p: &mut Parcel) -> AbiResult<Option<Vec<Option<CharSeq>>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        out.push(CharSeq::read(p)?);
    }
    Ok(Some(out))
}

/// Reads and discards the body of a span of the given kind (`TextUtils.CHAR_SEQUENCE_CREATOR` switch).
fn skip_span_body(p: &mut Parcel, kind: i32) -> AbiResult<()> {
    let words = |p: &mut Parcel, n: usize| -> AbiResult<()> {
        for _ in 0..n {
            p.read_i32()?;
        }
        Ok(())
    };
    match kind {
        // AlignmentSpan.Standard: writeString(mAlignment.name())
        1 => {
            p.read_string16()?;
        }
        // ForegroundColorSpan: int
        2 => words(p, 1)?,
        // RelativeSizeSpan / ScaleXSpan: float
        3 | 4 => words(p, 1)?,
        // StrikethroughSpan / UnderlineSpan: nothing
        5 | 6 => {}
        // StyleSpan: style, fontWeightAdjustment
        7 => words(p, 2)?,
        // BulletSpan: gap, wantColor, color, radius
        8 => words(p, 4)?,
        // QuoteSpan: color, stripe, gap
        9 => words(p, 3)?,
        // LeadingMarginSpan.Standard: first, rest
        10 => words(p, 2)?,
        // URLSpan: String16
        11 => {
            p.read_string16()?;
        }
        // BackgroundColorSpan
        12 => words(p, 1)?,
        // TypefaceSpan: family String16 + LeakyTypefaceStorage (pid, id)
        13 => {
            p.read_string16()?;
            words(p, 2)?;
        }
        // Superscript / Subscript
        14 | 15 => {}
        // AbsoluteSizeSpan: size, dip
        16 => words(p, 2)?,
        // TextAppearanceSpan (TextAppearanceSpan.java:310-342)
        17 => {
            p.read_string16()?; // family
            words(p, 2)?; // style, textSize
            for _ in 0..2 {
                // textColor, textColorLink: flag + ColorStateList
                if p.read_i32()? != 0 {
                    skip_color_state_list(p)?;
                }
            }
            words(p, 2)?; // typeface pid, id
            words(p, 1)?; // font weight
            if p.read_string16()?.is_some() {
                // writeParcelable(LocaleList): class name then LocaleList.writeToParcel (String8)
                read_string8(p)?;
            }
            words(p, 4)?; // shadow radius, dx, dy, color
            words(p, 3)?; // hasElegant, elegant, hasLetterSpacing
            words(p, 1)?; // letterSpacing
            p.read_string16()?; // fontFeatureSettings
            p.read_string16()?; // fontVariationSettings
        }
        // Annotation: key, value
        18 => {
            p.read_string16()?;
            p.read_string16()?;
        }
        // SuggestionSpan (SuggestionSpan.java:352)
        19 => {
            p.read_string_array()?;
            words(p, 1)?;
            p.read_string16()?;
            p.read_string16()?;
            words(p, 9)?;
        }
        // SpellCheckSpan / SuggestionRangeSpan
        20 | 21 => words(p, 1)?,
        // LocaleSpan: LocaleList (String8)
        23 => {
            read_string8(p)?;
        }
        // TtsSpan: type String16 + PersistableBundle
        24 => {
            p.read_string16()?;
            rbabi_intent::PersistableBundle::read_nullable(p)?;
        }
        // AccessibilityClickableSpan: id
        25 => words(p, 1)?,
        // LineBackgroundSpan.Standard / LineHeightSpan.Standard
        27 | 28 => words(p, 1)?,
        // AccessibilityReplacementSpan: contentDescription CharSequence
        29 => {
            CharSeq::read(p)?;
        }
        // NoWritingToolsSpan
        31 => {}
        22 | 26 | 30 => {
            return Err(AbiError::unsupported(format!(
                "CharSequence span kind {kind} (EasyEditSpan / AccessibilityURLSpan / LineBreakConfigSpan) cannot be skipped"
            )));
        }
        other => return Err(AbiError::bad(format!("bogus span encoding {other}"))),
    }
    Ok(())
}

/// `ColorStateList.writeToParcel` (ColorStateList.java:773): int N, N int arrays, an int array.
pub(crate) fn skip_color_state_list(p: &mut Parcel) -> AbiResult<()> {
    let n = p.read_i32()?;
    let n = check_count(p, n, 4)?;
    for _ in 0..n {
        p.read_i32_array()?;
    }
    p.read_i32_array()?;
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: StatusT) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(c: Option<&CharSeq>) -> (Vec<u8>, Option<CharSeq>) {
        let mut p = Parcel::new();
        CharSeq::write(c, &mut p);
        let bytes = p.data().to_vec();
        p.rewind();
        let r = CharSeq::read(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        (bytes, r)
    }

    #[test]
    fn plain_layout() {
        // TextUtils.java:842-849: writeInt(1); writeString8(s)
        let (b, r) = rt(Some(&"hi".into()));
        assert_eq!(b, [1, 0, 0, 0, 2, 0, 0, 0, b'h', b'i', 0, 0]);
        assert_eq!(r, Some(CharSeq::Plain("hi".into())));
    }

    #[test]
    fn null_layout() {
        let (b, r) = rt(None);
        assert_eq!(b, [1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(r, None);
    }

    #[test]
    fn styled_roundtrip_exact() {
        // text "bold!" with a StyleSpan(BOLD) on [0,4) and a ForegroundColorSpan(0xff0000ff) on [4,5)
        let mut p = Parcel::new();
        p.write_i32(0);
        write_string8(&mut p, Some("bold!"));
        p.write_i32(7); // STYLE_SPAN
        p.write_i32(1);
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(4);
        p.write_i32(33);
        p.write_i32(2); // FOREGROUND_COLOR_SPAN
        p.write_i32(0xff0000ffu32 as i32);
        p.write_i32(4);
        p.write_i32(5);
        p.write_i32(33);
        p.write_i32(0);
        let orig = p.data().to_vec();
        p.rewind();
        let c = CharSeq::read(&mut p).unwrap().unwrap();
        assert_eq!(c.as_str(), "bold!");
        assert_eq!(c.spans().len(), 2);
        assert_eq!(c.spans()[0].kind, 7);
        assert_eq!((c.spans()[0].start, c.spans()[0].end, c.spans()[0].flags), (0, 4, 33));
        let mut q = Parcel::new();
        CharSeq::write(Some(&c), &mut q);
        assert_eq!(q.data(), &orig[..]);
    }

    #[test]
    fn unsupported_span_is_a_typed_error() {
        let mut p = Parcel::new();
        p.write_i32(0);
        write_string8(&mut p, Some("x"));
        p.write_i32(22);
        p.rewind();
        let e = CharSeq::read(&mut p).unwrap_err();
        assert!(e.message.contains("span kind 22"), "{e}");
    }

    #[test]
    fn array_roundtrip() {
        let mut p = Parcel::new();
        write_char_sequence_array(&mut p, Some(&[Some("a".into()), None]));
        write_char_sequence_array(&mut p, None);
        p.rewind();
        assert_eq!(read_char_sequence_array(&mut p).unwrap(), Some(vec![Some("a".into()), None]));
        assert_eq!(read_char_sequence_array(&mut p).unwrap(), None);
    }
}
