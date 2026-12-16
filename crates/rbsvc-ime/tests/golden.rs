//! Golden bytes of every parcelable and transaction this crate writes by hand, derived from the Android 16 QPR2 Java
//! source (the `writeToParcel` sequence is quoted next to each expectation). Plus round trips of every reader.
//! Pure parcel work: no binder device is opened.

use rbabi_intent::Bundle;
use rbbinder::Parcel;
use rbime::*;
use rbsvc_ime::future::*;
use rbsvc_ime::ic_wire;
use rbsvc_ime::parcelables::*;
use rbsvc_ime::shell_bridge::*;

/// A byte builder that writes the way `android.os.Parcel` does.
#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn i(mut self, v: i32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn l(mut self, v: i64) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn f(self, v: f32) -> Self {
        self.i(v.to_bits() as i32)
    }
    fn pad(mut self) -> Self {
        while self.0.len() % 4 != 0 {
            self.0.push(0);
        }
        self
    }
    /// `writeString`: String16, `None` = -1.
    fn s16(mut self, s: Option<&str>) -> Self {
        match s {
            None => self.i(-1),
            Some(s) => {
                let u: Vec<u16> = s.encode_utf16().collect();
                self = self.i(u.len() as i32);
                for x in u {
                    self.0.extend_from_slice(&x.to_le_bytes());
                }
                self.0.extend_from_slice(&[0, 0]);
                self.pad()
            }
        }
    }
    /// `writeString8`: UTF-8 length, bytes, NUL, pad; `None` = -1.
    fn s8(mut self, s: Option<&str>) -> Self {
        match s {
            None => self.i(-1),
            Some(s) => {
                self = self.i(s.len() as i32);
                self.0.extend_from_slice(s.as_bytes());
                self.0.push(0);
                self.pad()
            }
        }
    }
    /// `TextUtils.writeToParcel` of an unstyled CharSequence: kind 1 + String8.
    fn cs(self, s: Option<&str>) -> Self {
        self.i(1).s8(s)
    }
    fn raw(mut self, b: &[u8]) -> Self {
        self.0.extend_from_slice(b);
        self
    }
}

fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
    0
}

fn dummy() -> rbbinder::SpIBinder {
    rbbinder::SpIBinder::new_local(rbbinder::FnService { descriptor: "dummy".into(), f: noop })
}

fn hex(b: &[u8]) -> String {
    Parcel::from_bytes(b.to_vec()).hex()
}

fn eq(p: &Parcel, w: W) {
    assert_eq!(p.hex(), hex(&w.0));
}

fn null_binder() -> Vec<u8> {
    let mut p = Parcel::new();
    p.write_strong_binder(None);
    p.data().to_vec()
}

// ---------------------------------------------------------------------------------------------
// InputConnectionCommandHeader / InputBindResult
// ---------------------------------------------------------------------------------------------

#[test]
fn command_header_is_a_typed_object_of_one_int() {
    // InputConnectionCommandHeader.java: writeInt(mSessionId); as an `in` argument the AIDL backend adds the marker
    let mut p = Parcel::new();
    InputConnectionCommandHeader(7).write_arg(&mut p);
    eq(&p, W::default().i(1).i(7));
    p.rewind();
    assert_eq!(InputConnectionCommandHeader::read_arg(&mut p).unwrap(), InputConnectionCommandHeader(7));
}

#[test]
fn input_bind_result_error_bytes() {
    // InputBindResult.java:283: writeInt(result); writeStrongInterface(method); writeInt(-1) [null accessibilitySessions];
    // writeInt(0) [null channel]; writeString(id); writeInt(sequence); writeBoolean(suppress)
    let mut p = Parcel::new();
    write_input_bind_result(&mut p, &InputBindResult::error(ResultCode::ErrorNoIme), None);
    eq(&p, W::default().i(6).raw(&null_binder()).i(-1).i(0).s16(None).i(-1).i(0));
}

#[test]
fn input_bind_result_with_session_and_id() {
    let mut r = InputBindResult::waiting(ResultCode::SuccessWaitingImeBinding, Some("com.rubisco.keyboard/.Ime".into()), 3);
    r.is_input_method_suppressing_spell_checker = true;
    let mut p = Parcel::new();
    write_input_bind_result(&mut p, &r, None);
    eq(&p, W::default().i(2).raw(&null_binder()).i(-1).i(0).s16(Some("com.rubisco.keyboard/.Ime")).i(3).i(1));
    p.rewind();
    let back = read_input_bind_result(&mut p).unwrap();
    assert_eq!(back.result, 2);
    assert_eq!(back.id.as_deref(), Some("com.rubisco.keyboard/.Ime"));
    assert_eq!((back.sequence, back.is_input_method_suppressing_spell_checker), (3, true));
    assert!(back.method.is_none() && !back.has_accessibility_sessions && !back.has_channel);
}

#[test]
fn input_bind_result_carries_the_session_binder() {
    let b = dummy();
    let r = InputBindResult { result: ResultCode::SuccessWithImeSession, session: Some(SessionId(5)), channel: None, id: None, sequence: 1, is_input_method_suppressing_spell_checker: false };
    let mut p = Parcel::new();
    write_input_bind_result(&mut p, &r, Some(&b));
    p.rewind();
    let back = read_input_bind_result(&mut p).unwrap();
    assert_eq!(back.result, 0);
    assert!(back.method.unwrap().ptr_eq(&b));
}

// ---------------------------------------------------------------------------------------------
// EditorInfo
// ---------------------------------------------------------------------------------------------

#[test]
fn editor_info_default_bytes() {
    // EditorInfo.java:1365: inputType, imeOptions, String privateImeOptions, internalImeOptions, cs actionLabel,
    // actionId, initialSelStart, initialSelEnd, initialCapsMode, mInitialToolType, cs hintText, cs label,
    // String packageName, Parcelable autofillId (null: writeString(null)), fieldId, String fieldName, Bundle extras
    // (null: -1), 2 handwriting ints, [flag editorinfo_handwriting_enabled] boolean, boolean hasSurroundingText,
    // LocaleList (String8 ""), String[] contentMimeTypes (null -1), UserHandle (USER_NULL), boolean, UserHandle
    let w = WireEditorInfo { package_name: Some("p".into()), ..Default::default() };
    let mut p = Parcel::new();
    w.write(&mut p);
    eq(
        &p,
        W::default()
            .i(0).i(0).s16(None).i(0)
            .cs(None).i(0).i(0).i(0).i(0).i(0)
            .cs(None).cs(None)
            .s16(Some("p"))
            .s16(None)
            .i(0).s16(None)
            .i(-1)
            .i(0).i(0)
            .i(0)
            .i(0)
            .s8(Some(""))
            .i(-1)
            .i(-10000)
            .i(0)
            .i(-10000),
    );
    p.rewind();
    assert_eq!(WireEditorInfo::read(&mut p).unwrap(), w);
    assert_eq!(p.data_avail(), 0);
}

#[test]
fn editor_info_filled_round_trip_and_core_conversion() {
    let mut extras = Bundle::new();
    extras.put_string("k", "v");
    let w = WireEditorInfo {
        input_type: 0x20001,
        ime_options: 6,
        private_ime_options: Some("x=y".into()),
        action_label: Some("Go".into()),
        action_id: 4,
        initial_sel_start: 1,
        initial_sel_end: 3,
        initial_caps_mode: 8192,
        initial_tool_type: 1,
        hint_text: Some("hint".into()),
        label: Some("lbl".into()),
        package_name: Some("com.example".into()),
        autofill_id: Some(AutofillId { view_id: 9, flags: AutofillId::FLAG_HAS_SESSION | AutofillId::FLAG_IS_VIRTUAL_INT, session_id: 4, virtual_int: 2, virtual_long: 0 }),
        field_id: 77,
        field_name: Some("email".into()),
        extras: Some(extras),
        supported_handwriting_gesture_types: 3,
        supported_handwriting_gesture_preview_types: 1,
        stylus_handwriting_enabled: true,
        initial_surrounding_text: Some(SurroundingText { text: "hello".into(), selection_start: 5, selection_end: 5, offset: 0 }),
        hint_locales: "en-US,fr".into(),
        content_mime_types: Some(vec!["image/png".into()]),
        target_input_method_user: Some(0),
        writing_tools_enabled: true,
        target_device_policy_user: None,
        internal_ime_options: 0x40,
    };
    let mut p = Parcel::new();
    w.write(&mut p);
    p.rewind();
    let back = WireEditorInfo::read(&mut p).unwrap();
    assert_eq!(back, w);
    assert_eq!(p.data_avail(), 0);
    let core = w.to_core();
    assert_eq!(core.package_name, "com.example");
    assert_eq!(core.hint_locales, Some(vec!["en-US".to_string(), "fr".to_string()]));
    assert_eq!(core.content_mime_types, vec!["image/png".to_string()]);
    assert_eq!(core.target_input_method_user, Some(0));
    assert_eq!(WireEditorInfo::from_core(&core).input_type, 0x20001);
}

#[test]
fn autofill_id_bytes() {
    // AutofillId.java:300: viewId, flags, [sessionId if FLAG_HAS_SESSION 0x4], [virtual int (0x1) | long (0x2)]
    let a = AutofillId { view_id: 9, flags: 0x4 | 0x2, session_id: 4, virtual_int: 0, virtual_long: 5 };
    let mut p = Parcel::new();
    a.write(&mut p);
    eq(&p, W::default().i(9).i(6).i(4).l(5));
    p.rewind();
    assert_eq!(AutofillId::read(&mut p).unwrap(), a);
}

// ---------------------------------------------------------------------------------------------
// subtypes, InputMethodInfo
// ---------------------------------------------------------------------------------------------

#[test]
fn subtype_bytes() {
    // InputMethodSubtype.java:883: nameResId, cs nameOverride, layoutLabelResId, cs layoutLabelNonLocalized,
    // String8 pkLanguageTag, String8 pkLayoutType, iconResId, String locale, String languageTag, String mode,
    // String extraValue, isAuxiliary, overridesImplicitlyEnabled, hashCode, subtypeId, isAsciiCapable
    let s = InputMethodSubtype::keyboard("en_US");
    let mut p = Parcel::new();
    write_subtype(&mut p, &s);
    eq(
        &p,
        W::default()
            .i(0).cs(Some("")).i(0).cs(Some("")).s8(Some("")).s8(Some("")).i(0)
            .s16(Some("en_US")).s16(Some("en-US")).s16(Some("keyboard")).s16(Some(""))
            .i(0).i(0).i(s.hash_code()).i(0).i(1),
    );
    p.rewind();
    assert_eq!(read_subtype(&mut p).unwrap(), s);
}

#[test]
fn subtype_hash_is_what_java_would_compute() {
    // "keyboard" locale en_US ascii-capable: Arrays.hashCode(Object[]{"en_US".hashCode(), "keyboard".hashCode(), "".hashCode(), 1237, 1237, 1231})
    let s = InputMethodSubtype::keyboard("en_US");
    let h = |s: &str| s.encode_utf16().fold(0i32, |a, u| a.wrapping_mul(31).wrapping_add(u as i32));
    let mut r = 1i32;
    for e in [h("en_US"), h("keyboard"), h(""), 1237, 1237, 1231] {
        r = r.wrapping_mul(31).wrapping_add(e);
    }
    assert_eq!(s.hash_code(), r);
}

#[test]
fn subtype_array_is_gzip_of_a_typed_array() {
    // InputMethodSubtypeArray.java:75: count; if count > 0: decompressedSize, writeByteArray(gzip(marshalled array))
    let v = vec![InputMethodSubtype::keyboard("en_US"), InputMethodSubtype::keyboard("fr_FR")];
    let mut p = Parcel::new();
    write_subtype_array(&mut p, &v);
    p.rewind();
    assert_eq!(p.read_i32().unwrap(), 2);
    let size = p.read_i32().unwrap();
    let gz = p.read_byte_array().unwrap().unwrap();
    assert_eq!(&gz[..2], &[0x1f, 0x8b], "gzip magic (GZIPInputStream)");
    p.rewind();
    assert_eq!(read_subtype_array(&mut p).unwrap(), v);
    assert!(size > 0);
    // empty: just the count
    let mut e = Parcel::new();
    write_subtype_array(&mut e, &[]);
    eq(&e, W::default().i(0));
}

#[test]
fn input_method_info_bytes_and_round_trip() {
    let imi = InputMethodInfo::rubisco_keyboard();
    let mut p = Parcel::new();
    write_input_method_info(&mut p, &imi, None);
    // head, InputMethodInfo.java:1090: String id, String settingsActivity, String8 languageSettings, isDefaultResId,
    // isAuxIme, supportsSwitching, inlineSuggestions, touchExploration (ints), 4 booleans, then the ResolveInfo
    let head = W::default()
        .s16(Some("com.rubisco.keyboard/.Ime")).s16(None).s8(None)
        .i(1).i(0).i(1).i(0).i(0)
        .i(0).i(1).i(0).i(0)
        // ResolveInfo.java:478: serviceInfo => writeInt(2)
        .i(2);
    assert_eq!(&p.data()[..head.0.len()], &head.0[..]);
    p.rewind();
    let back = read_input_method_info(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0, "whole parcel consumed");
    assert_eq!(back.id, imi.id);
    assert_eq!(back.package_name, "com.rubisco.keyboard");
    assert_eq!(back.service_name, "com.rubisco.keyboard.Ime");
    assert_eq!(back.subtypes, imi.subtypes);
    assert!(back.supports_switching_to_next_input_method && back.should_show_in_input_method_picker);
}

#[test]
fn input_method_info_tail_after_resolve_info() {
    // after mSubtypes: handledConfigChanges, supportsStylus, supportsConnectionlessStylus, String8 stylus attr
    let mut imi = InputMethodInfo::rubisco_keyboard();
    imi.config_changes = 0x10;
    imi.supports_stylus_handwriting = true;
    let mut p = Parcel::new();
    write_input_method_info(&mut p, &imi, None);
    let tail = W::default().i(0x10).i(1).i(0).s8(None);
    assert_eq!(&p.data()[p.data().len() - tail.0.len()..], &tail.0[..]);
}

#[test]
fn safe_list_is_a_blob_of_a_typed_array() {
    // InputMethodInfoSafeList.java: writeBlob(marshalled writeTypedArray(infos)); empty list: null blob (-1)
    let mut p = Parcel::new();
    write_input_method_info_safe_list(&mut p, &[]).unwrap();
    eq(&p, W::default().i(-1));
    let infos = vec![InputMethodInfo::rubisco_keyboard()];
    let mut p = Parcel::new();
    write_input_method_info_safe_list(&mut p, &infos).unwrap();
    // blob: length, BLOB_INPLACE (0), bytes; the bytes start with the array count 1 and the typed-object marker 1
    p.rewind();
    let n = p.read_i32().unwrap();
    assert_eq!(p.read_i32().unwrap(), 0);
    assert_eq!(p.read_i32().unwrap(), 1);
    assert_eq!(p.read_i32().unwrap(), 1);
    assert_eq!(n as usize % 4, 0);
    p.rewind();
    let back = read_input_method_info_safe_list(&mut p).unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].id, "com.rubisco.keyboard/.Ime");
}

// ---------------------------------------------------------------------------------------------
// input-connection value types
// ---------------------------------------------------------------------------------------------

#[test]
fn small_parcelable_bytes() {
    let mut p = Parcel::new();
    write_extracted_text_request(&mut p, &ExtractedTextRequest { token: 1, flags: 2, hint_max_lines: 3, hint_max_chars: 4 });
    eq(&p, W::default().i(1).i(2).i(3).i(4)); // ExtractedTextRequest.java:56

    let mut p = Parcel::new();
    write_extracted_text(&mut p, &ExtractedText { text: "ab".into(), start_offset: 1, partial_start_offset: 2, partial_end_offset: 3, selection_start: 4, selection_end: 5, flags: 6 });
    // ExtractedText.java:104: cs text, 6 ints, cs hint (null)
    eq(&p, W::default().cs(Some("ab")).i(1).i(2).i(3).i(4).i(5).i(6).cs(None));
    p.rewind();
    assert_eq!(read_extracted_text(&mut p).unwrap().text, "ab");

    let mut p = Parcel::new();
    write_surrounding_text(&mut p, &SurroundingText { text: "héllo".into(), selection_start: 1, selection_end: 2, offset: -1 });
    eq(&p, W::default().cs(Some("héllo")).i(1).i(2).i(-1)); // SurroundingText.java:126

    let mut p = Parcel::new();
    write_completion_info(&mut p, &CompletionInfo { id: 5, position: 2, text: Some("t".into()), label: None });
    eq(&p, W::default().l(5).i(2).cs(Some("t")).cs(None)); // CompletionInfo.java:146

    let mut p = Parcel::new();
    write_correction_info(&mut p, &CorrectionInfo { offset: 3, old_text: "a".into(), new_text: "b".into() });
    eq(&p, W::default().i(3).cs(Some("a")).cs(Some("b"))); // CorrectionInfo.java:82
}

#[test]
fn text_attribute_bytes() {
    // TextAttribute.java: writeStringList(suggestions); writePersistableBundle(empty) -> 0
    let mut p = Parcel::new();
    write_text_attribute(&mut p, &TextAttribute { text_conversion_suggestions: vec!["あ".into()] });
    eq(&p, W::default().i(1).s16(Some("あ")).i(0));
    p.rewind();
    assert_eq!(read_text_attribute(&mut p).unwrap().text_conversion_suggestions, vec!["あ".to_string()]);
}

#[test]
fn key_event_bytes() {
    // KeyEvent.java:4140: PARCEL_TOKEN_KEY_EVENT (2), id, deviceId, source, displayId, byte[] hmac (null -1), action,
    // keyCode, repeat, meta, scanCode, flags, long downTime, long eventTime, String characters
    let k = KeyEvent::soft(KeyEvent::ACTION_DOWN, KeyEvent::KEYCODE_ENTER, 1000);
    let mut p = Parcel::new();
    write_key_event(&mut p, &k);
    eq(&p, W::default().i(2).i(0).i(0).i(0).i(0).i(-1).i(0).i(66).i(0).i(0).i(0).i(6).l(1000).l(1000).s16(None));
    p.rewind();
    assert_eq!(read_key_event(&mut p).unwrap(), k);
}

#[test]
fn cursor_anchor_info_bytes() {
    // CursorAnchorInfo.java:182: hash = Objects.hashCode(composingText) * 31 + Arrays.hashCode(matrix) (:583), 3 ints,
    // cs composing, flags, 4 floats, typed null, typed null, float[] matrix, float[] visibleLineBounds (null), typed null
    let mut c = CursorAnchorInfo { selection_start: 1, selection_end: 2, composing_text_start: 0, composing_text: Some("ab".into()), insertion_marker_flags: 3, ..Default::default() };
    c.insertion_marker_horizontal = 1.5;
    c.matrix = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let h = |s: &str| s.encode_utf16().fold(0i32, |a, u| a.wrapping_mul(31).wrapping_add(u as i32));
    let mut ah = 1i32;
    for m in c.matrix {
        ah = ah.wrapping_mul(31).wrapping_add(m.to_bits() as i32);
    }
    let hash = h("ab").wrapping_mul(31).wrapping_add(ah);
    let mut p = Parcel::new();
    write_cursor_anchor_info(&mut p, &c);
    let mut w = W::default().i(hash).i(1).i(2).i(0).cs(Some("ab")).i(3).f(1.5).f(0.0).f(0.0).f(0.0).i(0).i(0).i(9);
    for m in c.matrix {
        w = w.f(m);
    }
    eq(&p, w.i(-1).i(0));
    p.rewind();
    let back = read_cursor_anchor_info(&mut p).unwrap();
    assert_eq!(back, c);
    assert_eq!(p.data_avail(), 0);
}

#[test]
fn input_content_info_round_trip() {
    let c = InputContentInfo { content_uri: "content://a/b".into(), description_mime_types: vec!["image/png".into()], link_uri: Some("https://x.org".into()) };
    let mut p = Parcel::new();
    write_input_content_info(&mut p, &c);
    p.rewind();
    let back = read_input_content_info(&mut p).unwrap();
    assert_eq!(back, c);
    assert_eq!(p.data_avail(), 0);
}

// ---------------------------------------------------------------------------------------------
// IRemoteInputConnection transactions
// ---------------------------------------------------------------------------------------------

fn token_bytes(descriptor: &str) -> W {
    // Parcel.writeInterfaceToken: strict mode policy, work source (-1), 'SYST', String16 descriptor
    let mut p = Parcel::new();
    p.write_interface_token(descriptor);
    W::default().raw(p.data())
}

#[test]
fn commit_text_bytes() {
    // IRemoteInputConnection.aidl: commitText(in InputConnectionCommandHeader header, CharSequence text, int newCursorPosition)
    let (code, p) = ic_wire::encode(&IcCall::CommitText { text: "hi".into(), new_cursor_position: 1, attribute: None }, 0, None);
    assert_eq!(code, 10);
    eq(&p, token_bytes(ic_wire::DESCRIPTOR).i(1).i(0).i(1).cs(Some("hi")).i(1));
}

#[test]
fn commit_text_with_attribute_uses_its_own_code() {
    let (code, p) = ic_wire::encode(
        &IcCall::CommitText { text: "x".into(), new_cursor_position: -1, attribute: Some(TextAttribute::default()) },
        4,
        None,
    );
    assert_eq!(code, 11);
    // header, cs, int, typed TextAttribute (marker, empty string list, empty persistable bundle)
    eq(&p, token_bytes(ic_wire::DESCRIPTOR).i(1).i(4).i(1).cs(Some("x")).i(-1).i(1).i(0).i(0));
}

#[test]
fn get_text_before_cursor_carries_a_pending_future() {
    // getTextBeforeCursor(header, int length, int flags, in AndroidFuture future): future = typed marker, done=false, binder
    let f = FutureStub::new(|_| {});
    let (code, p) = ic_wire::encode(&IcCall::GetTextBeforeCursor { length: 5, flags: 1 }, 2, Some(&f));
    assert_eq!(code, 1);
    let mut head = token_bytes(ic_wire::DESCRIPTOR).i(1).i(2).i(5).i(1).i(1).i(0);
    let mut fb = Parcel::new();
    fb.write_strong_binder(Some(&f));
    assert_eq!(&p.data()[..head.0.len()], &head.0[..]);
    let _ = &mut head;
    assert!(p.data().len() > head.0.len(), "binder object follows");
}

#[test]
fn every_call_round_trips_through_the_codec() {
    let attr = Some(TextAttribute { text_conversion_suggestions: vec!["s".into()] });
    let calls = vec![
        IcCall::GetTextBeforeCursor { length: 3, flags: 1 },
        IcCall::GetTextAfterCursor { length: 4, flags: 0 },
        IcCall::GetCursorCapsMode { req_modes: 0x7000 },
        IcCall::GetExtractedText { request: ExtractedTextRequest { token: 1, flags: 2, hint_max_lines: 3, hint_max_chars: 4 }, flags: 1 },
        IcCall::DeleteSurroundingText { before_length: 1, after_length: 2 },
        IcCall::DeleteSurroundingTextInCodePoints { before_length: 2, after_length: 1 },
        IcCall::SetComposingText { text: "ab".into(), new_cursor_position: 1, attribute: None },
        IcCall::SetComposingText { text: "ab".into(), new_cursor_position: 1, attribute: attr.clone() },
        IcCall::FinishComposingText,
        IcCall::CommitText { text: "日本語 😀".into(), new_cursor_position: 1, attribute: None },
        IcCall::CommitText { text: "x".into(), new_cursor_position: 1, attribute: attr.clone() },
        IcCall::CommitCompletion { completion: CompletionInfo { id: 3, position: 1, text: Some("a".into()), label: Some("b".into()) } },
        IcCall::CommitCorrection { correction: CorrectionInfo { offset: 1, old_text: "a".into(), new_text: "b".into() } },
        IcCall::SetSelection { start: 1, end: 5 },
        IcCall::PerformEditorAction { action_code: 3 },
        IcCall::PerformContextMenuAction { id: 16908322 },
        IcCall::BeginBatchEdit,
        IcCall::EndBatchEdit,
        IcCall::SendKeyEvent { event: KeyEvent::soft(KeyEvent::ACTION_UP, KeyEvent::KEYCODE_DEL, 5) },
        IcCall::ClearMetaKeyStates { states: 1 },
        IcCall::PerformSpellCheck,
        IcCall::PerformPrivateCommand { action: "act".into(), data: vec![("k".into(), "v".into())] },
        IcCall::SetComposingRegion { start: 1, end: 2, attribute: None },
        IcCall::SetComposingRegion { start: 1, end: 2, attribute: attr.clone() },
        IcCall::GetSelectedText { flags: 0 },
        IcCall::RequestCursorUpdates { cursor_update_mode: 3, cursor_update_filter: None, ime_display_id: 0 },
        IcCall::RequestCursorUpdates { cursor_update_mode: 3, cursor_update_filter: Some(2), ime_display_id: 1 },
        IcCall::RequestTextBoundsInfo { bounds: RectF { left: 0.0, top: 1.0, right: 2.0, bottom: 3.0 } },
        IcCall::CommitContent {
            info: InputContentInfo { content_uri: "content://x/y".into(), description_mime_types: vec!["image/gif".into()], link_uri: None },
            flags: 1,
            opts: vec![("a".into(), "b".into())],
        },
        IcCall::GetSurroundingText { before_length: 10, after_length: 5, flags: 0 },
        IcCall::SetImeConsumesInput { ime_consumes_input: true },
        IcCall::ReplaceText { start: 1, end: 3, text: "zz".into(), new_cursor_position: 1, attribute: attr.clone() },
    ];
    for call in calls {
        let reply = if call.expects_reply() {
            Some(dummy())
        } else {
            None
        };
        let (code, mut p) = ic_wire::encode(&call, 9, reply.as_ref());
        let name = rbifaces::r#gen::com::android::internal::inputmethod::i_remote_input_connection::method_name(code).unwrap();
        assert_eq!(name, call.method_name(), "code {code} must be the AIDL method of {call:?}");
        p.rewind();
        let d = ic_wire::decode(code, &mut p).unwrap_or_else(|e| panic!("{call:?}: decode failed {e}"));
        assert_eq!(d.session_id, 9);
        assert_eq!(d.call, call);
        assert_eq!(p.data_avail(), 0, "{call:?} left bytes");
        assert_eq!(d.reply.is_some(), call.expects_reply(), "{call:?}");
    }
}

#[test]
fn text_bounds_info_uses_a_result_receiver_binder() {
    let r = dummy();
    let (code, mut p) = ic_wire::encode(&IcCall::RequestTextBoundsInfo { bounds: RectF::default() }, 0, Some(&r));
    assert_eq!(code, 30);
    p.rewind();
    let d = ic_wire::decode(code, &mut p).unwrap();
    assert!(matches!(d.reply, Some(ic_wire::Reply::Receiver(_))));
}

#[test]
fn unmodelled_methods_are_refused_by_the_decoder() {
    let mut p = Parcel::new();
    p.write_interface_token(ic_wire::DESCRIPTOR);
    p.write_i32(1);
    p.write_i32(0);
    p.rewind();
    assert!(ic_wire::decode(23, &mut p).is_err()); // performHandwritingGesture
}

// ---------------------------------------------------------------------------------------------
// text with spans (what a real EditText answers)
// ---------------------------------------------------------------------------------------------

#[test]
fn styled_text_is_skipped_not_refused() {
    // TextUtils.writeToParcel of a Spanned: 0, String8, then (kind, body, start, end, flags)*, 0
    let w = W::default()
        .i(0).s8(Some("hi"))
        .i(6).i(0).i(2).i(33) // UnderlineSpan: no body
        .i(2).i(0xff0000).i(0).i(1).i(33) // ForegroundColorSpan
        .i(20).i(1).i(0).i(2).i(18) // SpellCheckSpan
        .i(0);
    let mut p = Parcel::from_bytes(w.0);
    assert_eq!(rbsvc_ime::wire::read_text(&mut p).unwrap().as_deref(), Some("hi"));
    assert_eq!(p.data_avail(), 0);
    // an unknown kind fails instead of desynchronising the parcel
    let w = W::default().i(0).s8(Some("hi")).i(99).i(0);
    assert!(rbsvc_ime::wire::read_text(&mut Parcel::from_bytes(w.0)).is_err());
}

// ---------------------------------------------------------------------------------------------
// AndroidFuture / ResultReceiver
// ---------------------------------------------------------------------------------------------

#[test]
fn future_completion_bytes_for_every_value_kind() {
    use std::sync::{Arc, Mutex};
    let got: Arc<Mutex<Vec<Result<FutureValue, String>>>> = Arc::default();
    let g = got.clone();
    let stub = FutureStub::new(move |r| g.lock().unwrap().push(r));
    let cases = vec![
        FutureValue::Null,
        FutureValue::Text("héllo".into()),
        FutureValue::Int(16384),
        FutureValue::Bool(true),
        FutureValue::ExtractedText(ExtractedText { text: "abc".into(), selection_start: 1, selection_end: 2, ..Default::default() }),
        FutureValue::SurroundingText(SurroundingText { text: "abc".into(), selection_start: 1, selection_end: 1, offset: 4 }),
    ];
    for c in &cases {
        complete_future(&stub, Ok(c.clone())).unwrap();
    }
    complete_future(&stub, Err(("java.lang.IllegalStateException", "boom"))).unwrap();
    let got = got.lock().unwrap();
    for (i, c) in cases.iter().enumerate() {
        assert_eq!(got[i].as_ref().unwrap(), c);
    }
    assert_eq!(got[cases.len()].as_ref().unwrap_err(), "java.lang.IllegalStateException: boom");
}

#[test]
fn future_value_bytes_follow_parcel_write_value() {
    // AndroidFuture.writeToParcel (:513): boolean done = true, boolean failed = false, writeValue(result);
    // as an `in` AndroidFuture argument of IAndroidFuture.complete: typed-object marker first.
    // writeValue(Integer): VAL_INTEGER (1), int; writeValue(Boolean): VAL_BOOLEAN (9), int; String: VAL_STRING (0), String16
    let cases: Vec<(FutureValue, W)> = vec![
        (FutureValue::Int(5), W::default().i(1).i(5)),
        (FutureValue::Bool(true), W::default().i(9).i(1)),
        (FutureValue::Text("a".into()), W::default().i(0).s16(Some("a"))),
        (FutureValue::Null, W::default().i(-1)),
    ];
    for (v, body) in cases {
        let f = {
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let s2 = seen.clone();
            let b = rbbinder::SpIBinder::Local(std::sync::Arc::new(rbbinder::FnService {
                descriptor: FUTURE_DESCRIPTOR.to_string(),
                f: move |_c, d: &mut Parcel, _r: &mut Parcel, _f| {
                    s2.lock().unwrap().push(d.data().to_vec());
                    0
                },
            }));
            (b, seen)
        };
        complete_future(&f.0, Ok(v)).unwrap();
        let sent = f.1.lock().unwrap()[0].clone();
        let expect = token_bytes(FUTURE_DESCRIPTOR).i(1).i(1).i(0).raw(&body.0);
        assert_eq!(hex(&sent), hex(&expect.0));
    }
}

#[test]
fn parcelable_future_value_is_length_prefixed() {
    // Android 16 writeValue(Parcelable): VAL_PARCELABLE (4), int byteLength, String16 class, body (Parcel.java:2653)
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let b = rbbinder::SpIBinder::Local(std::sync::Arc::new(rbbinder::FnService {
        descriptor: FUTURE_DESCRIPTOR.to_string(),
        f: move |_c, d: &mut Parcel, _r: &mut Parcel, _f| {
            s2.lock().unwrap().push(d.data().to_vec());
            0
        },
    }));
    let st = SurroundingText { text: "a".into(), selection_start: 1, selection_end: 1, offset: 0 };
    complete_future(&b, Ok(FutureValue::SurroundingText(st))).unwrap();
    let sent = seen.lock().unwrap()[0].clone();
    let body = W::default().s16(Some("android.view.inputmethod.SurroundingText")).cs(Some("a")).i(1).i(1).i(0);
    let expect = token_bytes(FUTURE_DESCRIPTOR).i(1).i(1).i(0).i(4).i(body.0.len() as i32).raw(&body.0);
    assert_eq!(hex(&sent), hex(&expect.0));
}

#[test]
fn result_receiver_send() {
    use std::sync::{Arc, Mutex};
    let got: Arc<Mutex<Vec<(i32, bool)>>> = Arc::default();
    let g = got.clone();
    let rr = ResultReceiverStub::new(move |c, b| g.lock().unwrap().push((c, b.is_some())));
    send_result(&rr, 1, None).unwrap();
    let mut b = Bundle::new();
    b.put_string("k", "v");
    send_result(&rr, 3, Some(&b)).unwrap();
    assert_eq!(*got.lock().unwrap(), vec![(1, false), (3, true)]);
}

// ---------------------------------------------------------------------------------------------
// the shell protocol
// ---------------------------------------------------------------------------------------------

fn editor() -> EditorInfo {
    EditorInfo {
        input_type: 1,
        ime_options: 6,
        private_ime_options: Some("p".into()),
        action_label: Some("Go".into()),
        action_id: 2,
        initial_sel_start: 1,
        initial_sel_end: 2,
        initial_caps_mode: 3,
        hint_text: Some("h".into()),
        label: None,
        package_name: "com.x".into(),
        field_id: 4,
        field_name: Some("f".into()),
        hint_locales: Some(vec!["en-US".into()]),
        content_mime_types: vec!["image/*".into()],
        target_input_method_user: None,
        initial_tool_type: 1,
    }
}

#[test]
fn every_shell_message_round_trips() {
    let msgs = vec![
        ShellMsg::Ime(ImeEffect::Bind { token: ImeToken(3), method_id: "com.rubisco.keyboard/.Ime".into(), display: 0 }),
        ShellMsg::Ime(ImeEffect::Unbind { token: ImeToken(3) }),
        ShellMsg::Ime(ImeEffect::Initialize { token: ImeToken(3), display: 0, nav_button_flags: 1 }),
        ShellMsg::Ime(ImeEffect::BindInput { client_uid: 10001, client_pid: 77, fallback_connection: ConnectionId(5) }),
        ShellMsg::Ime(ImeEffect::UnbindInput),
        ShellMsg::Ime(ImeEffect::StartInput {
            input_token: InputToken(9),
            connection: Some(ConnectionId(5)),
            editor_info: editor(),
            restarting: true,
            nav_button_flags: 0,
            ime_back_callback: Some(8),
            session: SessionId(2),
            client_uid: 10001,
            client_pid: 77,
            display: 0,
        }),
        ShellMsg::Ime(ImeEffect::FinishInput { input_token: Some(InputToken(9)) }),
        ShellMsg::Ime(ImeEffect::FinishInput { input_token: None }),
        ShellMsg::Ime(ImeEffect::Show { reason: ShowHideReason::ShowSoftInput, tracker: Some(TrackerToken(4)) }),
        ShellMsg::Ime(ImeEffect::Hide { reason: ShowHideReason::HideByPolicy, tracker: None }),
        ShellMsg::Ime(ImeEffect::UpdateSelection { old_sel_start: 1, old_sel_end: 2, new_sel_start: 3, new_sel_end: 4, candidates_start: -1, candidates_end: -1 }),
        ShellMsg::Ime(ImeEffect::ViewClicked { focus_changed: true }),
        ShellMsg::Ime(ImeEffect::UpdateCursor { rect: rbime::Rect { left: 1, top: 2, right: 3, bottom: 4 } }),
        ShellMsg::Ime(ImeEffect::UpdateCursorAnchorInfo {
            info: CursorAnchorInfo { selection_start: 1, selection_end: 1, composing_text: Some("ab".into()), matrix: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0], ..Default::default() },
        }),
        ShellMsg::Ime(ImeEffect::UpdateExtractedText { token: 2, text: ExtractedText { text: "t".into(), selection_start: 1, ..Default::default() } }),
        ShellMsg::Ime(ImeEffect::DisplayCompletions { completions: vec![CompletionInfo { id: 1, position: 0, text: Some("a".into()), label: None }] }),
        ShellMsg::Ime(ImeEffect::AppPrivateCommand { action: "a".into(), data: vec![("k".into(), "v".into())] }),
        ShellMsg::Ime(ImeEffect::InvalidateInput { editor_info: editor(), connection: ConnectionId(6), session_id: 3 }),
        ShellMsg::Ime(ImeEffect::RemoveImeSurface),
        ShellMsg::Ime(ImeEffect::SetSessionEnabled { session: SessionId(2), enabled: true }),
        ShellMsg::Ime(ImeEffect::FinishSession { session: SessionId(2) }),
        ShellMsg::Ime(ImeEffect::NavButtonFlagsChanged { flags: 2 }),
        ShellMsg::InputResult { request: RequestId(11), result: Ok(IcReply::Text(Some("hello".into()))) },
        ShellMsg::InputResult { request: RequestId(11), result: Ok(IcReply::Text(None)) },
        ShellMsg::InputResult { request: RequestId(12), result: Ok(IcReply::Int(8192)) },
        ShellMsg::InputResult { request: RequestId(13), result: Ok(IcReply::Bool(true)) },
        ShellMsg::InputResult { request: RequestId(14), result: Ok(IcReply::SurroundingText(Some(SurroundingText { text: "ab".into(), selection_start: 1, selection_end: 1, offset: 3 }))) },
        ShellMsg::InputResult { request: RequestId(15), result: Ok(IcReply::ExtractedText(None)) },
        ShellMsg::InputResult { request: RequestId(16), result: Ok(IcReply::TextBoundsInfoResult(1)) },
        ShellMsg::InputResult { request: RequestId(17), result: Err(IcFailure::TimedOut) },
        ShellMsg::InputResult { request: RequestId(18), result: Err(IcFailure::Cancelled) },
        ShellMsg::InputResult { request: RequestId(19), result: Err(IcFailure::Remote("boom".into())) },
        ShellMsg::WindowStatus { display: 0, vis: 3, back_disposition: 0, show_switcher: false },
        ShellMsg::ShowPicker {
            display: 0,
            user: 0,
            items: vec![
                PickerItem { ime_id: "a/.B".into(), subtype_index: -1, subtype: None },
                PickerItem { ime_id: "a/.B".into(), subtype_index: 0, subtype: Some(InputMethodSubtype::keyboard("en_US")) },
            ],
            selected_ime: "a/.B".into(),
            selected_subtype_index: 0,
        },
        ShellMsg::HidePicker { display: 0 },
        ShellMsg::InputMethodChanged { id: "a/.B".into() },
        ShellMsg::ListUpdated { user: 0 },
    ];
    for m in msgs {
        let (code, mut p) = m.write();
        p.rewind();
        let back = ShellMsg::read(code, &mut p).unwrap_or_else(|e| panic!("{m:?}: {e}"));
        assert_eq!(p.data_avail(), 0, "{m:?}");
        // a subtype keeps only the summary fields over the shell protocol
        match (&m, &back) {
            (ShellMsg::ShowPicker { items: a, .. }, ShellMsg::ShowPicker { items: b, .. }) => {
                assert_eq!(a.len(), b.len());
                assert_eq!(b[1].subtype.as_ref().unwrap().locale, "en_US");
                assert_eq!(b[1].subtype.as_ref().unwrap().subtype_id, a[1].subtype.as_ref().unwrap().hash_code());
            }
            _ => assert_eq!(m, back),
        }
    }
}

#[test]
fn shell_codes_are_distinct_and_documented_constants() {
    // the callback codes are the contract with the Dart side
    assert_eq!((cb::BIND, cb::START_INPUT, cb::INPUT_CONNECTION_RESULT, cb::INPUT_METHOD_LIST_UPDATED), (1, 6, 23, 28));
    assert_eq!((tx::CONNECT, tx::IME_CONNECTED, tx::COMMIT_TEXT, tx::GET_CURSOR_CAPS_MODE), (1, 10, 30, 47));
    assert_eq!(DESCRIPTOR, "com.rubisco.IImeShell");
    assert_eq!(SERVICE_NAME, "com.rubisco.ImeShellBridge");
}

