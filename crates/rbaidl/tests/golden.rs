//! Golden byte vectors: the exact bytes the Java backend of the AIDL compiler writes and reads
//! (`system/tools/aidl` at android16-qpr2-release) for signatures of `test.IEverything`.
//!
//! Derivation, for every vector, from:
//! * `generate_java_binder.cpp`, `GenerateProxyMethod`: `_data.writeInterfaceToken(DESCRIPTOR)`, then every `in`/`inout`
//!   argument with `WriteToParcelFor`, `mRemote.transact(Stub.TRANSACTION_x, _data, _reply, flags)`, `_reply.readException()`,
//!   the result with `CreateFromParcelFor`, then each `out`/`inout` argument with `ReadFromParcelFor`; an `out` array
//!   sends only `_data.writeInt(arg.length)`.
//! * `generate_java_binder.cpp`, `GenerateStubCode`: `data.enforceInterface(descriptor)`, arguments with `CreateFromParcelFor`,
//!   `reply.writeNoException()`, the result with `WriteToParcelFor`, then each `out`/`inout` argument.
//! * `aidl_to_java.cpp`: `WriteToParcelFor` / `CreateFromParcelFor` (int, long, String = `writeString` = String16,
//!   `writeByteArray`, `writeStringList`, parcelables `writeTypedObject` = int32 1 + `writeToParcel`, enums as their backing type...).
//! * `frameworks/base/core/java/android/os/Parcel.java`: `writeInterfaceToken` = policy word, work source, 'SYST', String16 descriptor;
//!   `writeException` = code, String16 message, int32 0 (no remote stack trace), service specific code.
//! * `generate_java.cpp`, `GenerateParcelableClass` / `GenerateUnionClass`: size-prefixed fields; tag then value.

#[path = "gen/mod.rs"]
mod r#gen;
mod common;
pub use common::Rect;

use std::sync::{Arc, Mutex};

use rbbinder::{FnService, Parcel, SpIBinder, Status};

use common::*;
use r#gen::test::color::Color;
use r#gen::test::i_everything::{self as ev, EverythingProxy, EverythingStub, IEverything};
use r#gen::test::point::Point;
use r#gen::test::shape::Shape;
use r#gen::test::small::Small;

const D: &str = "test.IEverything";

type Calls = Arc<Mutex<Vec<(u32, Vec<u8>, u32)>>>;

/// A remote that records the requests it gets and answers `reply` (the bytes after the call's status).
fn remote(reply: Vec<u8>) -> (EverythingProxy, Calls) {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let c = calls.clone();
    let b = SpIBinder::new_local(FnService {
        descriptor: D.to_string(),
        f: move |code: u32, data: &mut Parcel, r: &mut Parcel, flags: u32| {
            c.lock().unwrap().push((code, data.data().to_vec(), flags));
            r.write_bytes_padded(&reply);
            0
        },
    });
    (EverythingProxy::new(b), calls)
}

fn only_call(calls: &Calls) -> (u32, Vec<u8>, u32) {
    let c = calls.lock().unwrap();
    assert_eq!(c.len(), 1);
    c[0].clone()
}

fn req() -> W {
    W::new().token(D)
}

/// What a Java client sends to our stub; returns the reply bytes.
fn serve(code: u32, request: Vec<u8>, flags: u32) -> Vec<u8> {
    let b = EverythingStub::new(Everything::default()).into_binder();
    let mut data = Parcel::from_bytes(request);
    data.rewind();
    let r = b.transact(code, &data, flags).unwrap();
    r.data().to_vec()
}

fn point_default_bytes() -> W {
    // marker 1; size = 80 (itself 4 + x 4 + y 4 + label 12 + note 4 + color 4 + vals 12 + big 8 + f 4 + flag 4 + b 4 + c 4 + tags 4 + d 8)
    W::new()
        .i(1)
        .i(80)
        .i(5) // x = 5
        .i(0) // y
        .s16("pt") // label
        .i(-1) // note: null String16
        .i(2) // color GREEN as its int backing type
        .i(2)
        .i(1)
        .i(2) // vals: writeIntArray {1, 2}
        .l(0x7fffffff0) // big
        .i(0x3fc0_0000) // f = 1.5f
        .i(1) // flag
        .i(3) // b: writeByte = writeInt
        .i(97) // c: writeInt((int) 'a')
        .i(0) // tags: writeStringList of an empty list
        .l(0xC002_0000_0000_0000u64 as i64) // d = -2.25
}

// ---- Proxy: what we send, what we accept -------------------------------------------------------------------------

#[test]
fn proxy_add_int() {
    // declaration order: nothing=1, negate=2, addByte=3, nextChar=4, addInt=5
    let (p, calls) = remote(W::new().i(0).i(5).done());
    assert_eq!(p.add_int(2, 3).unwrap(), 5);
    let (code, data, flags) = only_call(&calls);
    assert_eq!(code, 5);
    assert_eq!(flags, 0);
    // policy word (STRICT_MODE_PENALTY_GATHER), work source -1, 'SYST', String16 "test.IEverything", 2, 3
    assert_eq!(data, req().i(2).i(3).done());
    assert_eq!(&data[..16], &[0, 0, 0, 0x80, 0xff, 0xff, 0xff, 0xff, b'T', b'S', b'Y', b'S', 16, 0, 0, 0]);
}

#[test]
fn proxy_string_is_string16() {
    let (p, calls) = remote(W::new().i(0).s16("héllo").done());
    assert_eq!(p.echo_string("héllo").unwrap(), "héllo");
    let (_, data, _) = only_call(&calls);
    // len 5 units, 68 00 e9 00 6c 00 6c 00 6f 00, NUL unit, no padding needed (12 bytes)
    assert_eq!(data, req().i(5).raw(&[0x68, 0, 0xe9, 0, 0x6c, 0, 0x6c, 0, 0x6f, 0, 0, 0]).done());
}

#[test]
fn proxy_null_string() {
    let (p, calls) = remote(W::new().i(0).i(-1).done());
    assert_eq!(p.echo_nullable_string(None).unwrap(), None);
    assert_eq!(only_call(&calls).1, req().i(-1).done());
}

#[test]
fn proxy_byte_array_is_length_then_padded_bytes() {
    let (p, calls) = remote(W::new().i(0).i(3).raw(&[9, 8, 7]).done());
    assert_eq!(p.echo_bytes(&[1, 2, 3]).unwrap(), vec![9, 8, 7]);
    assert_eq!(only_call(&calls).1, req().i(3).raw(&[1, 2, 3]).done());
}

#[test]
fn proxy_nullable_int_array() {
    let (p, calls) = remote(W::new().i(0).i(-1).done());
    assert_eq!(p.echo_nullable_ints(None).unwrap(), None);
    assert_eq!(only_call(&calls).1, req().i(-1).done());
    let (p, calls) = remote(W::new().i(0).i(2).i(7).i(8).done());
    assert_eq!(p.echo_nullable_ints(Some(&[7, 8])).unwrap(), Some(vec![7, 8]));
    assert_eq!(only_call(&calls).1, req().i(2).i(7).i(8).done());
}

#[test]
fn proxy_string_list_and_map() {
    let (p, calls) = remote(W::new().i(0).i(2).s16("a").s16("bc").done());
    assert_eq!(p.echo_string_list(&["a".to_string(), "bc".to_string()]).unwrap(), vec!["a", "bc"]);
    // writeStringList: count, then each writeString
    assert_eq!(only_call(&calls).1, req().i(2).s16("a").s16("bc").done());

    let (p, calls) = remote(W::new().i(0).i(1).s16("k").s16("v").done());
    let mut m = std::collections::BTreeMap::new();
    m.insert("k".to_string(), "v".to_string());
    assert_eq!(p.echo_string_map(&m).unwrap(), m);
    // generic Map<String, String> (aidl_to_java.cpp "Map"): writeInt(size), then writeString(key), writeString(value)
    assert_eq!(only_call(&calls).1, req().i(1).s16("k").s16("v").done());
}

#[test]
fn proxy_structured_parcelable() {
    let want = point_default_bytes();
    let (p, calls) = remote(W::new().i(0).raw(&want.0).done());
    let got = p.echo_point(&Point::default()).unwrap();
    assert_eq!(got, Point::default());
    // writeTypedObject: marker 1, then writeToParcel: size word counted from itself, then the fields
    assert_eq!(only_call(&calls).1, req().raw(&want.0).done());
}

#[test]
fn proxy_null_parcelable_is_a_zero_marker() {
    let (p, calls) = remote(W::new().i(0).i(0).done());
    assert_eq!(p.echo_nullable_point(None).unwrap(), None);
    assert_eq!(only_call(&calls).1, req().i(0).done());
}

#[test]
fn proxy_enums_are_their_backing_type() {
    let (p, calls) = remote(W::new().i(0).i(1).done());
    assert_eq!(p.echo_color(Color::RED).unwrap(), Color::RED);
    assert_eq!(only_call(&calls).1, req().i(1).done());
    // byte backing type: writeByte = writeInt
    let (p, calls) = remote(W::new().i(0).i(100).done());
    assert_eq!(p.echo_small(Small::C).unwrap(), Small::C);
    assert_eq!(only_call(&calls).1, req().i(100).done());
    // long backing type: int64
    let (p, calls) = remote(W::new().i(0).l(1 << 32).done());
    assert_eq!(p.echo_big(r#gen::test::big::Big::HUGE).unwrap(), r#gen::test::big::Big::HUGE);
    assert_eq!(only_call(&calls).1, req().l(1 << 32).done());
}

#[test]
fn proxy_union_is_tag_then_value() {
    // fields: circle=0, name=1, point=2, binder=3, longs=4
    let (p, calls) = remote(W::new().i(0).i(1).i(1).s16("x").done());
    let got = p.echo_shape(&Shape::Name("x".into())).unwrap();
    assert!(matches!(got, Shape::Name(ref s) if s == "x"));
    // writeTypedObject marker, tag, value
    assert_eq!(only_call(&calls).1, req().i(1).i(1).s16("x").done());
    let (p, calls) = remote(W::new().i(0).i(1).i(4).i(2).l(5).l(6).done());
    let got = p.echo_shape(&Shape::Longs(vec![5, 6])).unwrap();
    assert!(matches!(got, Shape::Longs(ref v) if *v == vec![5, 6]));
    assert_eq!(only_call(&calls).1, req().i(1).i(4).i(2).l(5).l(6).done());
}

#[test]
fn proxy_java_parcelable_has_marker_and_no_size() {
    let (p, calls) = remote(W::new().i(0).i(1).i(10).i(20).i(30).i(40).done());
    let r = Rect { left: 1, top: 2, right: 3, bottom: 4 };
    assert_eq!(p.echo_rect(&r).unwrap(), Rect { left: 10, top: 20, right: 30, bottom: 40 });
    // an unstructured parcelable: writeTypedObject = 1, then its own writeToParcel (here four ints)
    assert_eq!(only_call(&calls).1, req().i(1).i(1).i(2).i(3).i(4).done());
}

#[test]
fn proxy_char_sequence() {
    // writeInt(1) (non-null), then TextUtils.writeToParcel: writeInt(1) (not Spanned), writeString8
    let (p, calls) = remote(W::new().i(0).i(1).i(1).i(2).raw(b"ab\0").done());
    assert_eq!(p.echo_char_sequence("ab").unwrap(), "ab");
    assert_eq!(only_call(&calls).1, req().i(1).i(1).i(2).raw(b"ab\0").done());
}

#[test]
fn proxy_out_array_sends_only_its_length_and_reads_back_in_order() {
    // fillOut(out Point p, out int[] arr, out List<String> l, out Map<String,String> m, int n):
    // request: arr.length, then n. Reply: [no exception], p (marker + parcelable), arr, l, m.
    // the Point in the reply comes from an older peer that only knows x and y: size 12 = size word + 2 ints
    let reply = W::new()
        .i(0)
        .i(1)
        .i(12)
        .i(40)
        .i(41)
        .i(3)
        .i(1)
        .i(2)
        .i(3)
        .i(2)
        .s16("a")
        .s16("b")
        .i(1)
        .s16("k")
        .s16("v")
        .done();
    let (p, calls) = remote(reply);
    let mut pt = Point::default();
    let mut arr = vec![0; 3];
    let mut l = vec![];
    let mut m = Default::default();
    p.fill_out(&mut pt, &mut arr, &mut l, &mut m, 7).unwrap();
    assert_eq!(only_call(&calls).1, req().i(3).i(7).done());
    assert_eq!((pt.x, pt.y), (40, 41));
    assert_eq!(pt.label, "pt", "fields the peer did not send keep their defaults");
    assert_eq!(arr, vec![1, 2, 3]);
    assert_eq!(l, vec!["a", "b"]);
    assert_eq!(m.get("k").map(String::as_str), Some("v"));
}

#[test]
fn proxy_oneway_uses_flag_oneway_and_reads_nothing() {
    let (p, calls) = remote(vec![]);
    p.ping(9).unwrap();
    let (code, data, flags) = only_call(&calls);
    assert_eq!(code, ev::transactions::PING);
    assert_eq!(flags, 1, "FLAG_ONEWAY");
    assert_eq!(data, req().i(9).done());
}

#[test]
fn proxy_reads_java_exceptions() {
    // Parcel.writeException: code, String16 message, int32 0 (stack trace size), [service specific code]
    let (p, _) = remote(W::new().i(-3).s16("bad").i(0).done());
    assert_eq!(p.nothing(), Err(Status::illegal_argument("bad")));
    let (p, _) = remote(W::new().i(-1).s16("denied").i(0).done());
    assert_eq!(p.nothing(), Err(Status::security("denied")));
    let (p, _) = remote(W::new().i(-8).s16("svc").i(0).i(42).done());
    assert_eq!(p.nothing(), Err(Status::service_specific(42, "svc")));
    let (p, _) = remote(W::new().i(-5).i(-1).i(0).done());
    assert_eq!(p.nothing(), Err(Status::illegal_state("")), "a null message reads as empty");
    // a remote stack trace after the message is skipped: size 12 = itself + 8 bytes of data
    let (p, _) = remote(W::new().i(-4).s16("npe").i(12).i(0x1111).i(0x2222).done());
    assert_eq!(p.nothing(), Err(Status::null_pointer("npe")));
}

#[test]
fn proxy_skips_a_strict_mode_reply_header() {
    // EX_HAS_STRICTMODE_REPLY_HEADER (-128), header size counted from the size word, payload, then the
    // return value directly: Parcel.readExceptionCode returns 0 right after the header (no code follows)
    let (p, _) = remote(W::new().i(-128).i(12).i(0xaaaa).i(0xbbbb).i(5).done());
    assert_eq!(p.add_int(1, 1).unwrap(), 5);
}

// ---- Stub: what a Java client sends us -----------------------------------------------------------------------------

#[test]
fn stub_add_int() {
    assert_eq!(serve(5, req().i(2).i(3).done(), 0), W::new().i(0).i(5).done());
}

#[test]
fn stub_replies_zero_then_the_value() {
    assert_eq!(serve(ev::transactions::ECHO_NULLABLE_STRING, req().i(-1).done(), 0), W::new().i(0).i(-1).done());
    assert_eq!(serve(ev::transactions::ECHO_STRING, req().s16("hé").done(), 0), W::new().i(0).s16("hé").done());
    assert_eq!(
        serve(ev::transactions::ECHO_STRING_LIST, req().i(2).s16("a").s16("bc").done(), 0),
        W::new().i(0).i(2).s16("a").s16("bc").done()
    );
    assert_eq!(serve(ev::transactions::ECHO_BYTES, req().i(2).raw(&[5, 6]).done(), 0), W::new().i(0).i(2).raw(&[5, 6]).done());
}

#[test]
fn stub_parcelable_in_and_out() {
    let p = point_default_bytes();
    assert_eq!(serve(ev::transactions::ECHO_POINT, req().raw(&p.0).done(), 0), W::new().i(0).raw(&p.0).done());
    // a null Point
    assert_eq!(serve(ev::transactions::ECHO_NULLABLE_POINT, req().i(0).done(), 0), W::new().i(0).i(0).done());
}

#[test]
fn stub_writes_out_params_after_the_result() {
    // fillOut(out Point, out int[] (length 2), out List<String>, out Map<String,String>, int n=3)
    let got = serve(ev::transactions::FILL_OUT, req().i(2).i(3).done(), 0);
    let mut want = W::new().i(0).i(1);
    let mut pt = Parcel::new();
    rbbinder::Parcelable::write_to_parcel(&Point { x: 3, y: -3, label: "filled".into(), ..Point::default() }, &mut pt);
    want = want.raw(pt.data());
    want = want.i(2).i(3).i(6); // int[] {1*n, 2*n}
    want = want.i(2).s16("a").s16("b").i(1).s16("k").s16("v");
    assert_eq!(got, want.done());
}

#[test]
fn stub_exceptions() {
    // fail(kind): IllegalArgumentException(-3) with message, then stack trace size 0
    assert_eq!(serve(ev::transactions::FAIL, req().i(1).done(), 0), W::new().i(-3).s16("bad argument").i(0).done());
    // ServiceSpecificException: -8, message, 0, the error code
    assert_eq!(serve(ev::transactions::FAIL, req().i(3).done(), 0), W::new().i(-8).s16("service says no").i(0).i(42).done());
    assert_eq!(serve(ev::transactions::FAIL, req().i(2).done(), 0), W::new().i(-1).s16("no way").i(0).done());
}

#[test]
fn stub_oneway_writes_no_reply() {
    assert_eq!(serve(ev::transactions::PING, req().i(1).done(), 1), Vec::<u8>::new());
    // even an exception is not written for a oneway call
    assert_eq!(serve(ev::transactions::FAIL, req().i(1).done(), 1), Vec::<u8>::new());
}

#[test]
fn stub_wrong_interface_is_a_security_exception_with_java_text() {
    let bad = W::new().token("test.Other").i(0).done();
    assert_eq!(
        serve(ev::transactions::NOTHING, bad, 0),
        W::new().i(-1).s16("Binder invocation to an incorrect interface").i(0).done()
    );
}

#[test]
fn stub_unsupported_method_reply() {
    let m = ev::METHODS.iter().find(|m| m.name == "usesUnmapped").unwrap();
    assert_eq!(
        serve(m.code, req().i(1).i(2).done(), 0),
        W::new().i(-7).s16("IEverything.usesUnmapped").i(0).done()
    );
}

#[test]
fn stub_reads_a_java_union_and_a_typed_list() {
    // union Shape.Circle(5): marker, tag 0, int
    assert_eq!(serve(ev::transactions::ECHO_SHAPE, req().i(1).i(0).i(5).done(), 0), W::new().i(0).i(1).i(0).i(5).done());
    // List<Point> of two: count, then each writeTypedObject
    let p = point_default_bytes();
    let list = req().i(2).raw(&p.0).raw(&p.0).done();
    let want = W::new().i(0).i(2).raw(&p.0).raw(&p.0).done();
    assert_eq!(serve(ev::transactions::ECHO_POINT_LIST, list, 0), want);
}

#[test]
fn the_stub_ignores_what_a_newer_client_appends_to_a_parcelable() {
    // a Point with a trailing future field: size 84 instead of 80
    let mut p = point_default_bytes().0;
    p.splice(4..8, 84i32.to_le_bytes());
    p.extend_from_slice(&0x1234i32.to_le_bytes());
    let got = serve(ev::transactions::ECHO_POINT, req().raw(&p).done(), 0);
    // the reply holds only the fields we know
    assert_eq!(got, W::new().i(0).raw(&point_default_bytes().0).done());
}

#[test]
fn proxy_binder_is_a_flat_object_then_a_stability_word() {
    // Parcel.writeStrongBinder(null) -> libbinder flattenBinder: flat_binder_object { type BINDER_TYPE_BINDER ('sb*' | 0x85),
    // flags 0x17f (priority 0x7f | FLAT_BINDER_FLAG_ACCEPTS_FDS), binder 0, cookie 0 } (24 bytes),
    // then finishFlattenBinder's int32 stability word (0 = UNDECLARED). The reply carries the same for a null result.
    let null_binder = W::new().i(0x7362_2a85).i(0x17f).l(0).l(0).i(0);
    let (p, calls) = remote(W::new().i(0).raw(&null_binder.0).done());
    assert!(p.echo_nullable_binder(None).unwrap().is_none());
    assert_eq!(only_call(&calls).1, req().raw(&null_binder.0).done());
}
