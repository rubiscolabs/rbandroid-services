//! Round trips through generated code: a generated stub wired to a generated proxy over an in-process binder.
//! (The binder driver is not involved: `SpIBinder::transact` on a local binder dispatches directly.)

#[path = "gen/mod.rs"]
mod r#gen;
mod common;
pub use common::Rect;

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd};

use rbbinder::status::*;
use rbbinder::{Parcel, SpIBinder, Status};

use common::*;
use r#gen::test::big::Big;
use r#gen::test::color::Color;
use r#gen::test::i_callback::{CallbackProxy, ICallback};
use r#gen::test::i_everything::{self as ev, EverythingProxy, EverythingStub, IEverything};
use r#gen::test::i_ids;
use r#gen::test::point::Point;
use r#gen::test::shape::Shape;
use r#gen::test::small::Small;

fn setup() -> (EverythingProxy, SpIBinder) {
    let b = EverythingStub::new(Everything::default()).into_binder();
    (EverythingProxy::new(b.clone()), b)
}

fn proxy() -> EverythingProxy {
    setup().0
}

fn custom_point() -> Point {
    Point {
        x: -3,
        y: 77,
        label: "héllo 😀".into(),
        note: Some("n".into()),
        color: Color::BLUE,
        vals: vec![9, 8, 7],
        big: i64::MIN,
        f: -0.5,
        flag: false,
        b: -128,
        c: 0x20ac,
        tags: vec!["x".into(), "".into(), "zz".into()],
        d: 1e100,
    }
}

/// Unions hold binders, which have no PartialEq: compare the Debug text.
fn same(a: &Shape, b: &Shape) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

// ---- primitives ----------------------------------------------------------------------------------

#[test]
fn primitives_round_trip() {
    let p = proxy();
    p.nothing().unwrap();
    assert!(!p.negate(true).unwrap());
    assert!(p.negate(false).unwrap());
    assert_eq!(p.add_byte(100, 27).unwrap(), 127);
    assert_eq!(p.add_byte(100, 100).unwrap(), -56, "a byte wraps like Java's (byte) cast");
    assert_eq!(p.next_char(0x20ac).unwrap(), 0x20ad);
    assert_eq!(p.add_int(2, 3).unwrap(), 5);
    assert_eq!(p.add_int(i32::MAX, 1).unwrap(), i32::MIN);
    assert_eq!(p.add_long(1 << 40, 5).unwrap(), (1 << 40) + 5);
    assert_eq!(p.half_float(3.0).unwrap(), 1.5);
    assert_eq!(p.double_double(1e300).unwrap(), 2e300);
}

#[test]
fn strings_round_trip() {
    let p = proxy();
    for s in ["", "a", "ab", "abc", "héllo wörld", "😀 emoji", "中文", "line\nbreak\0nul"] {
        assert_eq!(p.echo_string(s).unwrap(), s);
        assert_eq!(p.echo_nullable_string(Some(s)).unwrap().as_deref(), Some(s));
        assert_eq!(p.echo_char_sequence(s).unwrap(), s);
        assert_eq!(p.echo_nullable_char_sequence(Some(s)).unwrap().as_deref(), Some(s));
    }
    assert_eq!(p.echo_nullable_string(None).unwrap(), None);
    assert_eq!(p.echo_nullable_char_sequence(None).unwrap(), None);
    assert_eq!(p.echo_nullable_string(Some("")).unwrap().as_deref(), Some(""), "empty is not null");
}

#[test]
fn arrays_round_trip() {
    let p = proxy();
    for n in 0..10u8 {
        let b: Vec<u8> = (0..n).collect();
        assert_eq!(p.echo_bytes(&b).unwrap(), b, "byte[] of length {n} (padding)");
    }
    assert_eq!(p.echo_nullable_ints(None).unwrap(), None);
    assert_eq!(p.echo_nullable_ints(Some(&[])).unwrap(), Some(vec![]));
    assert_eq!(p.echo_nullable_ints(Some(&[1, -2, 3])).unwrap(), Some(vec![1, -2, 3]));
    assert_eq!(p.echo_longs(&[i64::MIN, 0, i64::MAX]).unwrap(), vec![i64::MIN, 0, i64::MAX]);
    assert_eq!(p.echo_bools(&[true, false, true]).unwrap(), vec![true, false, true]);
    assert_eq!(p.echo_chars(&[0, 0x41, 0xffff]).unwrap(), vec![0, 0x41, 0xffff]);
    assert_eq!(p.echo_floats(&[0.5, -1.25]).unwrap(), vec![0.5, -1.25]);
    assert_eq!(p.echo_doubles(&[1e-300, 2.5]).unwrap(), vec![1e-300, 2.5]);
    let strs: Vec<String> = vec!["a".into(), "".into(), "héllo".into()];
    assert_eq!(p.echo_strings(&strs).unwrap(), strs);
    assert_eq!(p.echo_string_list(&strs).unwrap(), strs);
    assert_eq!(p.echo_string_list(&[]).unwrap(), Vec::<String>::new());
    assert_eq!(p.echo_nullable_string_list(None).unwrap(), None);
    assert_eq!(p.echo_nullable_string_list(Some(&strs)).unwrap(), Some(strs.clone()));
    let mut m = BTreeMap::new();
    m.insert("k1".to_string(), "v1".to_string());
    m.insert("k2".to_string(), "".to_string());
    assert_eq!(p.echo_string_map(&m).unwrap(), m);
    assert_eq!(p.echo_string_map(&BTreeMap::new()).unwrap(), BTreeMap::new());
}

// ---- parcelables -----------------------------------------------------------------------------------

#[test]
fn structured_parcelable_round_trip() {
    let p = proxy();
    let d = Point::default();
    assert_eq!(p.echo_point(&d).unwrap(), d);
    let c = custom_point();
    assert_eq!(p.echo_point(&c).unwrap(), c);
    assert_eq!(p.echo_nullable_point(None).unwrap(), None);
    assert_eq!(p.echo_nullable_point(Some(&c)).unwrap(), Some(c.clone()));
    let pts = vec![d.clone(), c.clone()];
    assert_eq!(p.echo_points(&pts).unwrap(), pts);
    assert_eq!(p.echo_point_list(&pts).unwrap(), pts);
    assert_eq!(p.echo_points(&[]).unwrap(), vec![]);
}

#[test]
fn defaults_come_from_the_aidl() {
    let d = Point::default();
    assert_eq!(d.x, 5);
    assert_eq!(d.y, 0);
    assert_eq!(d.label, "pt");
    assert_eq!(d.note, None);
    assert_eq!(d.color, Color::GREEN);
    assert_eq!(d.vals, vec![1, 2]);
    assert_eq!(d.big, 0x7fffffff0);
    assert_eq!(d.f, 1.5);
    assert!(d.flag);
    assert_eq!(d.b, 3);
    assert_eq!(d.c, 'a' as u16);
    assert!(d.tags.is_empty());
    assert_eq!(d.d, -2.25);
    assert_eq!(Point::ORIGIN, 0);
    assert_eq!(Point::KIND, "point");
    assert_eq!(same(&Shape::default(), &Shape::Circle(7)), true, "a union starts as its first field, with its default");
}

#[test]
fn enums_round_trip_and_keep_unknown_values() {
    let p = proxy();
    assert_eq!(p.echo_color(Color::RED).unwrap(), Color::RED);
    assert_eq!(p.echo_color(Color(99)).unwrap(), Color(99), "an unknown value survives");
    assert_eq!(Color::ALL, Color(7), "enumerator expressions are evaluated");
    assert_eq!(p.echo_small(Small::C).unwrap(), Small(100));
    assert_eq!(Small::A.0, 0);
    assert_eq!(Small::B.0, 1, "enumerators count up from the previous value");
    assert_eq!(p.echo_big(Big::HUGE).unwrap(), Big(1 << 32));
    assert_eq!(p.echo_colors(&[Color::RED, Color::BLUE]).unwrap(), vec![Color::RED, Color::BLUE]);
    assert_eq!(Color::default(), Color(0));
    // arrays of enums are arrays of their backing type (byte-backed: a byte[])
    assert_eq!(p.echo_smalls(&[Small::A, Small::C, Small(-3)]).unwrap(), vec![Small::A, Small::C, Small(-3)]);
    assert_eq!(p.echo_bigs(&[Big::ONE, Big::HUGE]).unwrap(), vec![Big::ONE, Big::HUGE]);
}

#[test]
fn maps_of_parcelables_and_binders_and_inout_string_arrays() {
    let p = proxy();
    let mut m = BTreeMap::new();
    m.insert("a".to_string(), custom_point());
    m.insert("b".to_string(), Point::default());
    assert_eq!(p.echo_point_map(&m).unwrap(), m);
    let bnd = Recorder::default().binder();
    let mut bm = BTreeMap::new();
    bm.insert("k".to_string(), bnd.clone());
    let got = p.echo_binder_map(&bm).unwrap();
    assert!(got["k"].ptr_eq(&bnd));
    let mut v = vec!["abc".to_string(), "dé".to_string()];
    p.upper_all(&mut v).unwrap();
    assert_eq!(v, vec!["ABC", "DÉ"]);
    // out arrays and lists of parcelables
    let mut pts = vec![Point::default(), Point::default(), Point::default()];
    let mut l = vec![];
    p.fill_points(&mut pts, &mut l).unwrap();
    assert_eq!(pts.iter().map(|p| p.x).collect::<Vec<_>>(), vec![0, 10, 20]);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].x, 99);
}

#[test]
fn unions_round_trip() {
    let p = proxy();
    for s in [
        Shape::Circle(-1),
        Shape::Name("nm".into()),
        Shape::Point(custom_point()),
        Shape::Binder(None),
        Shape::Longs(vec![1, 2, 3]),
    ] {
        assert!(same(&p.echo_shape(&s).unwrap(), &s));
    }
    let b = Recorder::default().binder();
    match p.echo_shape(&Shape::Binder(Some(b.clone()))).unwrap() {
        Shape::Binder(Some(got)) => assert!(got.ptr_eq(&b)),
        other => panic!("{other:?}"),
    }
    assert_eq!(Shape::Name(String::new()).tag(), Shape::TAG_NAME);
}

#[test]
fn mapped_and_opaque_parcelables_round_trip() {
    let p = proxy();
    let r = Rect { left: 1, top: 2, right: 3, bottom: 4 };
    assert_eq!(p.echo_rect(&r).unwrap(), r);
    let b = rbaidl::rt::Bundle { magic: rbaidl::rt::BUNDLE_MAGIC, data: vec![1, 2, 3, 4, 5, 6, 7, 8], has_intent: true };
    assert_eq!(p.echo_bundle(&b).unwrap(), b);
    assert_eq!(p.echo_bundle(&Default::default()).unwrap(), Default::default());
}

// ---- binders and descriptors --------------------------------------------------------------------------

#[test]
fn binders_round_trip() {
    let p = proxy();
    let a = Recorder::default().binder();
    let b = Recorder::default().binder();
    assert!(p.echo_binder(&a).unwrap().ptr_eq(&a));
    assert!(p.echo_nullable_binder(Some(&b)).unwrap().unwrap().ptr_eq(&b));
    assert!(p.echo_nullable_binder(None).unwrap().is_none());
    assert!(p.echo_callback(&a).unwrap().ptr_eq(&a));
    let got = p.echo_binders(&[a.clone(), b.clone()]).unwrap();
    assert!(got[0].ptr_eq(&a) && got[1].ptr_eq(&b));
    let got = p.echo_binder_array(&[b.clone(), a.clone()]).unwrap();
    assert!(got[0].ptr_eq(&b) && got[1].ptr_eq(&a));
    assert!(p.echo_binders(&[]).unwrap().is_empty());
}

#[test]
fn a_callback_interface_is_called_back_through_its_proxy() {
    let p = proxy();
    let rec = Recorder::default();
    p.call_back(&rec.binder(), 5).unwrap();
    assert_eq!(*rec.events.lock().unwrap(), vec![(5, "hello".to_string())]);
    assert_eq!(rec.binders.lock().unwrap().len(), 1);
}

fn fstat_ino(fd: &OwnedFd) -> (u64, u64) {
    let mut st: libc_stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat on a valid descriptor into a zeroed struct of the right layout.
    let r = unsafe { fstat(fd.as_raw_fd(), &mut st) };
    assert_eq!(r, 0);
    (st.st_dev, st.st_ino)
}

#[repr(C)]
struct libc_stat {
    st_dev: u64,
    st_ino: u64,
    rest: [u64; 18],
}
unsafe extern "C" {
    fn fstat(fd: i32, st: *mut libc_stat) -> i32;
}

#[test]
fn file_descriptors_round_trip() {
    let p = proxy();
    let f: OwnedFd = std::fs::File::open("/proc/self/exe").unwrap().into();
    let want = fstat_ino(&f);
    let got = p.echo_pfd(&f).unwrap();
    assert_eq!(fstat_ino(&got), want, "ParcelFileDescriptor");
    assert_ne!(got.as_raw_fd(), f.as_raw_fd());
    let got = p.echo_fd(&f).unwrap();
    assert_eq!(fstat_ino(&got), want, "FileDescriptor");
}

// ---- out and inout ---------------------------------------------------------------------------------------

#[test]
fn out_parameters_are_filled_by_the_callee() {
    let p = proxy();
    let mut pt = Point::default();
    let mut arr = vec![0; 4];
    let mut l = vec!["stale".to_string()];
    let mut m = BTreeMap::new();
    p.fill_out(&mut pt, &mut arr, &mut l, &mut m, 3).unwrap();
    assert_eq!(pt.x, 3);
    assert_eq!(pt.y, -3);
    assert_eq!(pt.label, "filled");
    assert_eq!(arr, vec![3, 6, 9, 12], "the callee sizes an out array from the length the caller sent");
    assert_eq!(l, vec!["a", "b"], "an out list is replaced");
    assert_eq!(m.get("k").map(String::as_str), Some("v"));
}

#[test]
fn inout_parameters_go_both_ways() {
    let p = proxy();
    let mut pt = Point { x: 21, ..Point::default() };
    let mut arr = vec![1, 2, 3];
    let mut l = vec!["x".to_string()];
    p.double_in_out(&mut pt, &mut arr, &mut l).unwrap();
    assert_eq!(pt.x, 42);
    assert_eq!(arr, vec![2, 4, 6]);
    assert_eq!(l, vec!["x", "added"]);
}

#[test]
fn nullable_inout_parcelable() {
    let p = proxy();
    let mut pt = None;
    assert_eq!(p.maybe_in_out(&mut pt).unwrap(), None);
    assert_eq!(pt.as_ref().map(|p| p.x), Some(1));
    let mut pt = Some(Point { x: 10, ..Point::default() });
    let ret = p.maybe_in_out(&mut pt).unwrap();
    assert_eq!(ret.map(|p| p.x), Some(10));
    assert_eq!(pt.map(|p| p.x), Some(11));
}

#[test]
fn many_arguments() {
    assert_eq!(proxy().sum_all(1, "abc", 10, &[100, 200]).unwrap(), 1 + 3 + 10 + 300);
}

// ---- exceptions ---------------------------------------------------------------------------------------------

#[test]
fn exceptions_round_trip() {
    let p = proxy();
    assert_eq!(p.fail(0), Ok(()));
    assert_eq!(p.fail(1), Err(Status::illegal_argument("bad argument")));
    assert_eq!(p.fail(2), Err(Status::security("no way")));
    assert_eq!(p.fail(3), Err(Status::service_specific(42, "service says no")));
    assert_eq!(p.fail(4), Err(Status::illegal_state("not now")));
    assert_eq!(p.fail(5), Err(Status::null_pointer("null!")));
    assert_eq!(p.fail(6), Err(Status::unsupported("nope")));
    assert_eq!(p.fail_service(), Err(Status::service_specific(-7, "")));
}

#[test]
fn a_transport_error_is_the_status_of_the_transaction() {
    // the implementation returns Status::Transport(DEAD_OBJECT): the caller's transact() fails with it
    assert_eq!(proxy().fail(7), Err(Status::Transport(DEAD_OBJECT)));
}

#[test]
fn unimplemented_methods_answer_unsupported() {
    // after_unsupported is implemented; make one that is not: a stub over an empty implementation
    struct Nothing;
    impl IEverything for Nothing {}
    let p = EverythingProxy::new(EverythingStub::new(Nothing).into_binder());
    let e = p.add_int(1, 2).unwrap_err();
    assert_eq!(e, Status::unsupported("IEverything.addInt"));
}

// ---- oneway ---------------------------------------------------------------------------------------------------

#[test]
fn oneway_calls_return_at_once_and_reply_nothing() {
    let imp = std::sync::Arc::new(Everything::default());
    struct Shared(std::sync::Arc<Everything>);
    macro_rules! fwd {
        () => {};
    }
    fwd!();
    impl IEverything for Shared {
        fn ping(&self, x: i32) -> rbbinder::Result<()> {
            self.0.ping(x)
        }
        fn ping_string(&self, s: &str, p: &Point) -> rbbinder::Result<()> {
            self.0.ping_string(s, p)
        }
    }
    let b = EverythingStub::new(Shared(imp.clone())).into_binder();
    let p = EverythingProxy::new(b.clone());
    p.ping(7).unwrap();
    p.ping_string("s", &custom_point()).unwrap();
    assert_eq!(*imp.pings.lock().unwrap(), vec![7]);
    assert_eq!(imp.ping_strings.lock().unwrap()[0], ("s".to_string(), custom_point()));

    // raw: what a oneway request gets back is nothing
    let mut data = Parcel::new();
    data.write_interface_token(ev::DESCRIPTOR);
    data.write_i32(9);
    let reply = b.transact(ev::transactions::PING, &data, rbbinder::FLAG_ONEWAY).unwrap();
    assert_eq!(reply.data_size(), 0);
    assert_eq!(imp.pings.lock().unwrap().len(), 2);
}

#[test]
fn oneway_interface_makes_every_method_oneway() {
    assert!(r#gen::test::i_callback::METHODS.iter().all(|m| m.oneway));
    assert!(ev::METHODS.iter().find(|m| m.name == "ping").unwrap().oneway);
    assert!(!ev::METHODS.iter().find(|m| m.name == "addInt").unwrap().oneway);
}

// ---- the stub's edges -----------------------------------------------------------------------------------------------

fn raw_call(b: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> std::result::Result<Parcel, i32> {
    let mut data = Parcel::new();
    build(&mut data);
    b.transact(code, &data, 0)
}

#[test]
fn unknown_transaction_code() {
    let (_, b) = setup();
    let e = raw_call(&b, 4000, |d| d.write_interface_token(ev::DESCRIPTOR)).unwrap_err();
    assert_eq!(e, UNKNOWN_TRANSACTION);
}

#[test]
fn a_request_for_another_interface_is_a_security_exception() {
    let (_, b) = setup();
    let mut r = raw_call(&b, ev::transactions::NOTHING, |d| d.write_interface_token("test.IOther")).unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    // no token at all
    let mut r = raw_call(&b, ev::transactions::NOTHING, |d| d.write_i32(0)).unwrap();
    assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_SECURITY));
}

#[test]
fn meta_transactions_are_answered() {
    let (_, b) = setup();
    assert!(b.ping());
    assert_eq!(b.interface_descriptor().unwrap(), "test.IEverything");
}

#[test]
fn methods_blocked_by_unmapped_types_reply_unsupported_without_reading_arguments() {
    let (p, b) = setup();
    let uses = ev::METHODS.iter().find(|m| m.name == "usesUnmapped").unwrap();
    assert!(!uses.supported);
    let mut r = raw_call(&b, uses.code, |d| {
        d.write_interface_token(ev::DESCRIPTOR);
        d.write_i32(0xdead); // arguments in an unknown format: never read
    })
    .unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e, Status::unsupported("IEverything.usesUnmapped"));
    for n in ["returnsUnmapped", "rawList"] {
        assert!(!ev::METHODS.iter().find(|m| m.name == n).unwrap().supported, "{n}");
    }
    // the methods after them keep their numbers and work
    assert_eq!(p.after_unsupported(41).unwrap(), 42);
}

#[test]
fn truncated_requests_fail_the_transaction() {
    let (_, b) = setup();
    let r = raw_call(&b, ev::transactions::ADD_INT, |d| {
        d.write_interface_token(ev::DESCRIPTOR);
        d.write_i32(1); // the second int is missing
    });
    assert_eq!(r.unwrap_err(), NOT_ENOUGH_DATA);
}

#[test]
fn a_null_for_a_non_nullable_string_reads_as_empty_and_for_a_parcelable_is_a_null_pointer_exception() {
    let (_, b) = setup();
    let mut r = raw_call(&b, ev::transactions::ECHO_STRING, |d| {
        d.write_interface_token(ev::DESCRIPTOR);
        d.write_string16(None);
    })
    .unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_string16().unwrap().as_deref(), Some(""));
    let mut r = raw_call(&b, ev::transactions::ECHO_POINT, |d| {
        d.write_interface_token(ev::DESCRIPTOR);
        d.write_i32(0); // the typed-object marker: null
    })
    .unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_NULL_POINTER));
}

#[test]
fn an_out_array_longer_than_a_million_is_refused() {
    let (_, b) = setup();
    let r = raw_call(&b, ev::transactions::FILL_OUT, |d| {
        d.write_interface_token(ev::DESCRIPTOR);
        d.write_i32(1_000_001);
    });
    assert_eq!(r.unwrap_err(), BAD_VALUE);
}

// ---- tables and constants ------------------------------------------------------------------------------------------------

#[test]
fn method_tables_and_codes() {
    assert_eq!(ev::transactions::NOTHING, 1);
    assert_eq!(ev::transactions::ADD_INT, 5);
    assert_eq!(ev::method_name(5), Some("addInt"));
    assert_eq!(ev::method_name(0), None);
    assert_eq!(ev::DESCRIPTOR, "test.IEverything");
    assert_eq!(ev::VERSION, 4);
    // explicit ids: FIRST_CALL_TRANSACTION + id
    assert_eq!(i_ids::transactions::A, 6);
    assert_eq!(i_ids::transactions::B, 3);
    assert_eq!(i_ids::transactions::C, 10);
    assert_eq!(i_ids::method_name(3), Some("b"));
    let codes: Vec<u32> = ev::METHODS.iter().map(|m| m.code).collect();
    assert_eq!(codes, (1..=codes.len() as u32).collect::<Vec<_>>());
}

#[test]
fn explicit_ids_dispatch_to_the_right_method() {
    use r#gen::test::i_ids::{IIds, IdsProxy, IdsStub};
    struct Ids;
    impl IIds for Ids {
        fn c(&self, x: i32) -> rbbinder::Result<i32> {
            Ok(x * 3)
        }
    }
    let p = IdsProxy::new(IdsStub::new(Ids).into_binder());
    assert_eq!(p.c(14).unwrap(), 42);
    assert!(p.a().is_err());
}

// ---- structured parcelables across versions -----------------------------------------------------------------------------------

#[test]
fn trailing_fields_unknown_to_a_reader_are_skipped() {
    use rbbinder::Parcelable;
    // a newer writer: a Point with two extra fields after the known ones
    let mut p = Parcel::new();
    let start = p.begin_parcelable();
    let pt = custom_point();
    // write the known fields through the generated writer, into a scratch parcel, and splice them in
    let mut known = Parcel::new();
    pt.write_to_parcel(&mut known);
    p.write_bytes_padded(&known.data()[4..]);
    p.write_i32(0x1234);
    p.write_str16("future field");
    p.end_parcelable(start);
    p.write_i32(0x7777); // what follows the parcelable
    p.rewind();
    assert_eq!(Point::read_from_parcel(&mut p).unwrap(), pt);
    assert_eq!(p.read_i32().unwrap(), 0x7777);
}

#[test]
fn missing_trailing_fields_keep_their_defaults() {
    use rbbinder::Parcelable;
    // an older writer that only knew x and y
    let mut p = Parcel::new();
    let start = p.begin_parcelable();
    p.write_i32(11);
    p.write_i32(22);
    p.end_parcelable(start);
    p.rewind();
    let got = Point::read_from_parcel(&mut p).unwrap();
    assert_eq!((got.x, got.y), (11, 22));
    assert_eq!(got.label, "pt");
    assert_eq!(got.color, Color::GREEN);
    assert_eq!(got.d, -2.25);
}

#[test]
fn a_parcelable_size_below_four_is_refused() {
    use rbbinder::Parcelable;
    for size in [0, 1, 3, -5] {
        let mut p = Parcel::new();
        p.write_i32(size);
        p.rewind();
        assert!(Point::read_from_parcel(&mut p).is_err(), "size {size}");
    }
    // a size beyond the data
    let mut p = Parcel::new();
    p.write_i32(1000);
    p.rewind();
    assert!(Point::read_from_parcel(&mut p).is_err());
}

#[test]
fn unknown_union_tag_is_refused() {
    use rbbinder::Parcelable;
    let mut p = Parcel::new();
    p.write_i32(9);
    p.rewind();
    assert!(Shape::read_from_parcel(&mut p).is_err());
}

#[test]
fn empty_parcelable_is_just_its_size() {
    use r#gen::test::empty::Empty;
    use rbbinder::Parcelable;
    let mut p = Parcel::new();
    Empty::default().write_to_parcel(&mut p);
    assert_eq!(p.data(), &[4, 0, 0, 0]);
}

// ---- concurrency: the generated stub is Send + Sync ----------------------------------------------------------------------------

#[test]
fn proxies_can_be_used_from_threads() {
    let p = std::sync::Arc::new(proxy());
    let hs: Vec<_> = (0..4)
        .map(|i| {
            let p = p.clone();
            std::thread::spawn(move || {
                for j in 0..50 {
                    assert_eq!(p.add_int(i, j).unwrap(), i + j);
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
}

#[test]
fn proxy_wraps_any_binder_and_debug_prints() {
    let (p, b) = setup();
    assert!(p.binder().ptr_eq(&b));
    let q: EverythingProxy = b.clone().into();
    assert!(q.into_binder().ptr_eq(&b));
    let cb = CallbackProxy::new(Recorder::default().binder());
    cb.on_event(1, "x").unwrap();
    assert!(!format!("{cb:?}").is_empty());
}

#[test]
fn opted_in_arguments_and_results_may_be_null() {
    let (p, b) = setup();
    let q = Point { x: 2, ..Point::default() };
    assert_eq!(p.null_in(None, None, &q).unwrap(), 200);
    let rec = Recorder::default().binder();
    assert_eq!(p.null_in(Some(&rec), Some(&q), &q).unwrap(), 211);
    assert_eq!(p.null_ret(0).unwrap(), None);
    assert_eq!(p.null_ret(1).unwrap(), Some(Point::default()));
    // a null for an argument that is not listed is still a NullPointerException
    let mut r = raw_call(&b, ev::transactions::NULL_IN, |d| {
        d.write_interface_token(ev::DESCRIPTOR);
        d.write_strong_binder(None);
        d.write_i32(0); // p: null
        d.write_i32(0); // q: null, not listed
    })
    .unwrap();
    assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_NULL_POINTER));
}
